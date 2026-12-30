# 部署 yi-code 中继

yi-code 的多机同步与手机网页版统一使用 `https://mobile.yicode.dev`。自托管可使用任意云厂商或服务器，只需一个支持 HTTPS/WSS 的反向代理、一个 Node.js 24 中继实例和手机 NSH Web 静态文件。在线主机负责保存会话、执行任务和授权设备。

## 准备文件

从源码部署时，在仓库的 `mobile/` 目录用 Node.js 24 和 Native Shell 0.9.0 构建手机网页。

```sh
npm ci
nsh package --target web -o .nsh/out/cloud
```

将生成的 `.nsh/out/cloud/yi-code/` 内容放入 `cloud/public/`，确认入口为 `cloud/public/index.html`。使用中继部署压缩包时，解压后进入含有 `Dockerfile` 和 `public/` 的目录。下文中的启动命令在 `cloud/` 或该解压目录执行。

## 初始化一套中继

在共享主机上用 Node.js 24 生成配置。地址只包含 HTTPS 协议、域名和可选端口。以下命令从仓库根目录执行，使用 Windows 的默认工作台数据目录。

```powershell
node cloud/init.mjs https://relay.example.com "$env:LOCALAPPDATA/yi-code/data"
```

macOS 的默认目录为 `~/Library/Application Support/yi-code/data`。使用自定义目录时传入主机实际使用的数据目录。脚本生成部署令牌，将地址和原始令牌写入本机 `relay.json`，并输出 `YI_RELAY_TOKEN_SHA256`。若该目录已有配置，可在新的本地目录生成配置，再通过工作台的 **设置 → 多机同步** 保存。

云端将等号后的 64 位小写十六进制摘要设为环境变量 `YI_RELAY_TOKEN_SHA256`。接入同一部署的共享主机使用同一地址和原始令牌。`relay.json` 仅放在共享主机的工作台数据目录，电脑客户端和手机通过邀请配对。

## 启动服务

支持容器的云平台可直接用本目录作为构建上下文。自行运行容器时，先把上一步的摘要设为当前终端的环境变量，再执行以下命令。示例将容器端口交给同机的 HTTPS 反向代理。

```sh
docker build -t yi-code-relay .
docker run -d --name yi-code-relay -e YI_RELAY_TOKEN_SHA256 -p 127.0.0.1:8080:8080 yi-code-relay
```

也可以使用 Node.js 24 直接运行。

```sh
npm ci
npm test
npm start
```

服务监听 `PORT` 指定的端口，默认 8080。使用有效证书终止 TLS，将同一域名的静态文件请求和 `/v2/` 下的 WebSocket 升级请求转发给同一实例。代理须保留 `Authorization`、`Origin`，并通过 `Host` 或 `X-Forwarded-Host` 提供外部域名和端口。发送 `X-Forwarded-Proto` 时应设为 `https`。连接空闲超时建议至少 60 秒，并允许并发长连接。

| WSS 路径 | 用途 | 部署令牌 |
| --- | --- | --- |
| `/v2/host/<主机公钥>` | 共享主机注册在线状态 | `Authorization: Bearer <令牌>` |
| `/v2/channel/<通道 ID>` | 共享主机接入中继分配的数据通道 | `Authorization: Bearer <令牌>` |
| `/v2/client/<主机公钥>` | 电脑或手机连接目标主机 | 无 |

中继按主机公钥路由，仅在内存中登记在线连接和待接入通道。会话数据用 `Noise_IK_25519_ChaChaPoly_BLAKE2s` 在客户端与主机间端到端加密。主机按客户端公钥执行所有配对、角色、工作区和撤销检查。

## 连接和切换

主机在 **设置 → 多机同步** 中点击 **共享本机**，或运行 `yi serve --share office`。在同一设置页生成邀请，或在主机的另一个同数据目录终端运行 `yi host invite --role owner`。Owner 电脑具有完全控制权限，Operator 手机只能执行授权操作，Viewer 手机只读。手机邀请默认使用 Operator，可选工作区。邀请以链接或二维码交付，有效期 120 秒，只能使用一次。

电脑将邀请链接粘贴到 **设置 → 多机同步**，或通过标准输入交给 `yi host pair --name 笔记本`。手机扫码打开该部署的同源网页。新旧协议互斥，升级或更换中继地址后重新配对。[配对与设备管理命令](../README.md#多机同步)
