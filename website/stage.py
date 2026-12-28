"""在 GitHub Actions 打包与签名发布阶段之间通过私有 GCS 中转桶传递产物。"""

import argparse
from pathlib import Path
import re
import sys
from google.cloud import storage


def normalize_prefix(prefix):
    cleaned = prefix.strip("/")
    if not cleaned or ".." in cleaned.split("/"):
        raise ValueError("invalid staging prefix")
    return cleaned


def upload(bucket_name, prefix, attempt, directory):
    if attempt < 1:
        raise ValueError("attempt must be positive")
    root = normalize_prefix(prefix)
    files = sorted(p for p in directory.iterdir() if p.is_file())
    if not files:
        raise ValueError(f"no package files found in: {directory}")
    bucket = storage.Client().bucket(bucket_name)
    for path in files:
        blob_name = f"{root}/{attempt}/{path.name}"
        blob = bucket.blob(blob_name)
        blob.upload_from_filename(str(path), if_generation_match=0)
        print(f"Uploaded gs://{bucket_name}/{blob_name} ({path.stat().st_size} bytes)")


def download(bucket_name, prefix, directory):
    root = normalize_prefix(prefix)
    pattern = re.compile(rf"^{re.escape(root)}/(\d+)/([^/]+)$")
    client = storage.Client()
    latest = {}
    for blob in client.list_blobs(bucket_name, prefix=f"{root}/"):
        match = pattern.match(blob.name)
        if not match:
            continue
        attempt = int(match.group(1))
        filename = match.group(2)
        if filename not in latest or attempt > latest[filename][0]:
            latest[filename] = (attempt, blob)
    if not latest:
        raise ValueError(f"no staged packages found under gs://{bucket_name}/{root}/")
    directory.mkdir(parents=True, exist_ok=True)
    for filename, (attempt, blob) in sorted(latest.items()):
        dest = directory / filename
        blob.download_to_filename(str(dest))
        print(f"Downloaded {filename} (attempt {attempt}, {dest.stat().st_size} bytes)")


def cleanup(bucket_name, prefix):
    root = normalize_prefix(prefix)
    client = storage.Client()
    removed = 0
    for blob in client.list_blobs(bucket_name, prefix=f"{root}/"):
        blob.delete()
        removed += 1
    print(f"Cleaned gs://{bucket_name}/{root}/ ({removed} objects)")


def main():
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    if hasattr(sys.stderr, "reconfigure"):
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_up = sub.add_parser("upload")
    p_up.add_argument("--bucket", required=True)
    p_up.add_argument("--prefix", required=True)
    p_up.add_argument("--attempt", type=int, required=True)
    p_up.add_argument("directory", type=Path)

    p_down = sub.add_parser("download")
    p_down.add_argument("--bucket", required=True)
    p_down.add_argument("--prefix", required=True)
    p_down.add_argument("directory", type=Path)

    p_clean = sub.add_parser("cleanup")
    p_clean.add_argument("--bucket", required=True)
    p_clean.add_argument("--prefix", required=True)

    args = parser.parse_args()
    if args.command == "upload":
        upload(args.bucket, args.prefix, args.attempt, args.directory)
    elif args.command == "download":
        download(args.bucket, args.prefix, args.directory)
    elif args.command == "cleanup":
        cleanup(args.bucket, args.prefix)


if __name__ == "__main__":
    main()
