# yi-code 移动端

手机连接正在运行的 Windows 工作台。桌面端负责运行智能体、管理项目文件和处理审批。手机显示所选工作区的未归档会话，进入会话后读取最近 60 条消息，每条最多显示 25,000 个字符。

## 扫码连接工作台

首次使用时配置 [SSH 桥接网关](gateway/README.md#随工作台启动)。之后打开 yi-code，工作台会自动启动网关。进入 **设置 → 移动端**，确认云端已连接和授权范围后，点「生成配对二维码」。配对码有效期两分钟，刷新会使上一张码立即失效。也可从电脑浏览器打开[手机配对页](http://127.0.0.1:8788/)。

- 鸿蒙扫码版应用在连接页点「扫描配对二维码」，由系统 ScanKit 识别并自动连接。
- Android、iOS、鸿蒙均可用手机系统相机扫码，打开 HTTPS 链接直接进入网页版。Android 和 iOS 原生应用可在系统扫码识别后复制链接，回到应用点「粘贴配对链接」。同一张码只能在一个入口使用。
- 手动连接时，在「移动端」点「生成并复制令牌」，将工作台地址和令牌填入手机。

令牌持有人可查看授权范围内的会话、新建会话并发送任务。全部工作区授权包含独立对话和后续新增的工作区。桥接网关签发的令牌有效期为 8 小时。更新应用、刷新网页或重启工作台后会自动恢复有效授权，到期时间按首次签发计算。电脑和工作台需保持在线。

手机会将 HTTPS 工作台地址和令牌保存在应用本地存储中，网页版使用当前站点的 `localStorage`。手机点「断开连接」会清除本机记录。电脑端「撤销全部授权」立即作废全部令牌及待用二维码。授权到期或被撤销后，手机下次请求时会清除记录并提示重新配对。

## 查找和切换工作区

连接后在「项目与工作区」按项目浏览，或输入项目名、工作区名搜索。点工作区进入会话列表。桌面端的「对话」位于「未关联项目」分组。桌面端增删或重命名项目后，点目录右上角的刷新按钮更新。

在会话列表顶部点「切换工作区」返回目录，当前工作区会有标记。切换时沿用本次授权，各区草稿独立保留在内存中。手机选择与电脑窗口的选中项相互独立。

## 查找会话和跟进任务

在工作区内按会话名称或智能体搜索，可同时筛选「进行中」「待处理」「未读」。待处理包括待审批、待回答和失败的会话。审批和回答提问在电脑端完成。返回列表时保留搜索和筛选条件。

前台会话列表每 15 秒刷新，打开的会话每 2.5 秒刷新。切到后台会暂停轮询，回到前台立即刷新。助手回复支持 Markdown 排版，点「复制」获取消息原文，点代码块右上角复制代码，点链接复制地址。

## 新建会话

在工作区底部点「新建会话」，可填写会话名称并选择智能体。模型、思考强度和速度按桌面端可用选项显示。切换智能体时会清除上一个智能体的参数。桌面端首次连接某个智能体后，可点「刷新选项」获取模型列表。未指定的参数和权限沿用桌面端配置。

点「创建会话」可先建空会话。填写首条消息后点「创建并发送」，工作台会先应用选项再发送消息。两种方式都会在当前工作区创建独立会话。

## 局域网直连

启动 `yi-code.exe`。在工作台所在的电脑上安装 Node.js 22 或更高版本，进入本目录，用配套的 `yi.exe` 查找要开放的工作区 ID。

```powershell
$yi = 'D:\code\yi-code\yi.exe'
& $yi workspace list --json
```

在 PowerShell 中将工作区 ID、监听地址和 PEM 文件路径换成自己的值。要开放全部工作区，将 `--workspace '工作区ID'` 换成 `--all-workspaces`。证书需要包含手机访问的主机名，手机系统需要信任签发该证书的 CA。

```powershell
node gateway/server.mjs --yi $yi --workspace '工作区ID' `
  --host 192.168.1.20 --port 8787 `
  --cert D:\certs\fullchain.pem --key D:\certs\privkey.pem
```

在手机上输入与证书匹配的地址，例如 `https://dev.example.com:8787`，再粘贴网关启动时输出的访问令牌。令牌持有人可读取该工作区的对话，并向其中的智能体发送任务。按 `Ctrl+C` 停止独立网关，重新启动会生成新令牌。

省略 `--host`、`--cert` 和 `--key` 时，网关监听 `http://127.0.0.1:8787`，供同机浏览器调试或本机 HTTPS 反向代理转发。手机安装包使用 HTTPS，Android 和鸿蒙的网络策略会限制明文 HTTP。网关通过 `yi.exe` 连接工作台，使用自定义数据目录时，在启动网关的终端设置同一个 `YI_CODE_DATA_DIR`。[网关接口](gateway/README.md)

## 构建与验证

安装 [Native Shell 0.9.0](https://github.com/longbridge/nsh/releases/tag/v0.9.0)，在 `mobile` 目录执行以下命令。

```sh
nsh check
nsh test
npm ci --prefix gateway
node --test gateway/*.test.mjs src/host.test.mjs
```

| 平台 | 构建环境 | 命令 |
| --- | --- | --- |
| Android | Android SDK 36、Build Tools 和 JDK 17 | `nsh package --target android -o .nsh/out/android` |
| iOS 模拟器 | macOS、Xcode 和 iOS 模拟器 | `nsh package --target ios-simulator --run` |
| iPhone | macOS 和 Xcode | `nsh package --target ios`，安装到设备需指定 `--sign` 与 `--profile` |
| 鸿蒙 | Node.js 和 DevEco Studio | `nsh package --target web -o .nsh/out/web`，再按[鸿蒙构建步骤](harmony/README.md)同步资源并打包 HAP |

Android 与 iOS 使用 NSH 原生视图。鸿蒙的 Stage 应用通过 ArkWeb 加载 HAP 内的 NSH Web 产物。修改共用的 `src/` 后，需重新打包对应平台。

`nsh test` 在无头引擎中运行。用例使用模拟网络响应，覆盖配对链接校验、启动配对、扫码取消、鉴权失败后重连、首条消息、自动刷新、断开清除令牌和续聊失败后的草稿重试。`pair-host.test.tsx` 的宿主模拟限无头环境。

- Android 设备测试使用 NSH 0.9.0 的开发宿主，需要额外安装 SDK Platform 35 和 Platform-Tools。连接测试设备后执行 `nsh test --target android`。[NSH Android 环境](https://github.com/longbridge/nsh/blob/v0.9.0/website/zh-CN/docs/android.md)
- 在 Mac 上执行 `nsh test --target ios` 验证 iOS 模拟器。
- 执行 `nsh test --target web` 在浏览器中运行同一套用例。
