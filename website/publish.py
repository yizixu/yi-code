"""生成签名更新清单，显式指定存储桶时上传发行文件。"""

import argparse
from base64 import b64decode, b64encode
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
from zipfile import ZipFile

from cryptography.hazmat.primitives.serialization import load_pem_private_key
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from packaging.version import Version


def describe(path):
    with path.open('rb') as stream:
        digest = hashlib.file_digest(stream, 'sha256').hexdigest()
    return {'file': path.name, 'sha256': digest, 'size': path.stat().st_size}


def signed_manifest(key, payload):
    message = json.dumps(payload, ensure_ascii=False, separators=(',', ':'))
    signature = b64encode(key.sign(message.encode())).decode()
    data = json.dumps({'payload': message, 'signature': signature}, ensure_ascii=False).encode()
    if len(data) > 65536:
        raise ValueError('清单超过 64 KiB，请缩短更新说明')
    return data


def prepare(directory, version, notes, key, public_key):
    if not isinstance(key, Ed25519PrivateKey) or key.public_key().public_bytes_raw() != public_key:
        raise ValueError('签名密钥与编译公钥不匹配')
    if not re.fullmatch(r'\d+\.\d+\.\d+(-beta\.\d+)?', version, re.ASCII):
        raise ValueError('版本必须是 x.y.z 或 x.y.z-beta.N')
    if not notes.strip():
        raise ValueError('更新说明不能为空')
    setup = directory / f'yi-code-Setup-{version}.exe'
    archive = directory / f'yi-code-{version}-windows-x64.zip'
    image = directory / f'yi-code-{version}-macos-intel.dmg'
    with ZipFile(archive) as bundle:
        if sorted(bundle.namelist()) != ['yi-code.exe', 'yi.exe'] or bundle.testzip():
            raise ValueError('更新 ZIP 必须包含完整的 yi-code.exe 和 yi.exe')
    with setup.open('rb') as stream:
        if stream.read(2) != b'MZ':
            raise ValueError('Windows 安装包格式无效')
    with image.open('rb') as stream:
        stream.seek(-512, 2)
        if stream.read(4) != b'koly':
            raise ValueError('DMG 格式无效')

    info = {'version': version, 'notes': notes.strip(), 'published_at': datetime.now(timezone.utc).isoformat()}
    windows = {**info, **describe(archive), 'installer': describe(setup)}
    mac = {**info, **describe(image)}
    manifests = {}
    for name, payload in [('update.json', windows), ('mac.json', mac)]:
        data = signed_manifest(key, payload)
        if '-' not in version:
            manifests[name] = data
        manifests['beta-' + name] = data
    checksums = [f"{item['sha256']}  {item['file']}\n" for item in [windows, windows['installer'], mac]]
    (directory / 'SHA256SUMS').write_text(''.join(checksums), encoding='utf-8', newline='\n')
    return [archive, setup, image], manifests


def deploy(bucket, packages, manifests, site, public_key):
    assets = sorted(site.iterdir(), key=lambda p: p.name == 'index.html')
    if any(not p.is_file() or p.is_symlink() or p.suffix not in {'.html', '.css', '.js', '.svg', '.webp'}
           for p in assets):
        raise ValueError('请使用独立的静态官网导出目录')
    # 预先核对已发布的清单。每个指针只允许向前更新，用对象代次防止并发覆盖。
    pending = []
    for name, data in manifests.items():
        generation = 0
        current = bucket.get_blob(name)
        if current:
            generation = current.generation
            raw = current.download_as_bytes(if_generation_match=generation)
            previous = json.loads(raw)
            public_key.verify(b64decode(previous['signature'], validate=True), previous['payload'].encode())
            old = json.loads(previous['payload'])
            new = json.loads(json.loads(data)['payload'])
            if Version(old['version']) > Version(new['version']):
                if name.startswith('beta-') and '-' not in new['version']:
                    continue
                raise ValueError(f'{name} 已发布更高版本')
            if old['version'] == new['version']:
                for field in ('sha256', 'size', 'file', 'installer', 'notes'):
                    if old.get(field) != new.get(field):
                        raise ValueError(f'{name} 同版本内容已变化，请提高版本号')
                # 重试沿用已上线的发布时间与签名，保证镜像中的清单一致。
                manifests[name] = raw
                continue
        pending.append((name, data, generation))

    for path in packages:
        blob = bucket.get_blob(path.name)
        if blob:
            with path.open('rb') as stream:
                digest = hashlib.file_digest(stream, 'md5').digest()
            if blob.md5_hash != b64encode(digest).decode():
                raise ValueError(f'同名发行包已存在且内容不同：{path.name}')
            continue
        blob = bucket.blob(path.name)
        blob.cache_control = 'public,max-age=31536000,immutable'
        blob.content_disposition = f'attachment; filename="{path.name}"'
        blob.upload_from_filename(str(path), if_generation_match=0)

    if 'update.json' in manifests:
        for path in assets:
            blob = bucket.blob(path.name)
            blob.cache_control = 'no-cache'
            blob.upload_from_filename(str(path))
    for name, data, generation in pending:
        blob = bucket.blob(name)
        blob.cache_control = 'no-store'
        blob.upload_from_string(data, content_type='application/json', if_generation_match=generation)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('version')
    parser.add_argument('notes')
    parser.add_argument('--bucket')
    parser.add_argument('--site', type=Path)
    args = parser.parse_args()
    if args.bucket is not None and (not args.bucket or not args.site or not (args.site / 'index.html').is_file()):
        parser.error('上传需要存储桶名称和静态官网目录')
    key = load_pem_private_key(os.environ.pop('YI_CODE_SIGNING_KEY').encode(), password=None)
    packages, manifests = prepare(args.directory, args.version, args.notes, key,
                                  b64decode(os.environ['YI_CODE_SITE_KEY'], validate=True))
    if args.bucket:
        from google.cloud import storage
        deploy(storage.Client().bucket(args.bucket), packages, manifests, args.site, key.public_key())
    for name, data in manifests.items():
        (args.directory / name).write_bytes(data)
    print('已上传' if args.bucket else '已签名', args.version, *manifests)


if __name__ == '__main__':
    main()
