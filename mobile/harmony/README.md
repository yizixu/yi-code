# yi-code HarmonyOS NEXT

这个 Stage 应用在 ArkWeb 中运行 longbridge/nsh v0.9.0 官方 Web 后端生成的静态站点。页面、交互和业务逻辑来自 `mobile/src/` 的同一份 TSX。工程使用 HarmonyOS 5.0.0（API 12）作为最低兼容版本，使用 API 26 编译和打包。[NSH v0.9.0 Web 打包文档](https://github.com/longbridge/nsh/blob/v0.9.0/website/zh-CN/docs/web.md#发布应用) · [ArkWeb 事件文档](https://developer.huawei.com/consumer/cn/doc/harmonyos-references/arkts-basic-components-web-events)

## 构建未签名 HAP

在 `mobile/` 执行。`nsh` 使用 v0.9.0，`-o` 指定父目录，NSH 按 `nsh.json` 的 `name` 追加 `yi-code`。若已有最新 Web 产物，直接从同步命令开始。

```powershell
npm ci
nsh package --target web -o .nsh/out/web
node harmony/scripts/sync-web.mjs .nsh/out/web/yi-code
```

同步时使用完整的静态站点和 `mobile/icon.png`。脚本保留目录结构及文件原始字节，跳过有原件的 `.br` 和 `.gz` 副本，整目录替换上次的 Web 资源，并将图标复制到 Stage 资源目录。生成的资源和构建输出均被 Git 忽略。Web 打包使用相对资源 URL 和根路径，省略 `--asset-url`。同步和构建依次执行。

用 DevEco Studio 打开 `mobile/harmony/`，或从该目录运行以下命令。将 `$studio` 设置为本机 DevEco Studio 的安装路径。

```powershell
$studio = 'D:\program\HarmonyOS\DevEco Studio'
$env:DEVECO_SDK_HOME = "$studio\sdk"
$env:JAVA_HOME = "$studio\jbr"
$env:PATH = "$studio\tools\node;$studio\tools\ohpm\bin;$env:JAVA_HOME\bin;$env:PATH"
& "$studio\tools\node\node.exe" "$studio\tools\hvigor\bin\hvigorw.js" --mode module -p product=default -p module=entry@default -p buildMode=debug assembleHap --no-daemon
```

输出为 `entry/build/default/outputs/default/entry-default-unsigned.hap`。支持安装未签名调试包的 HarmonyOS 模拟器可使用 SDK 的 `hdc` 直接安装运行。

```powershell
hdc list targets
$device = '模拟器地址'
hdc -t $device install -r entry/build/default/outputs/default/entry-default-unsigned.hap
hdc -t $device shell aa start -a EntryAbility -b io.github.yizixu.yicode
```

## ArkWeb 加载和连接

- `https://yi-code.invalid/` 是包内资源的固定源。ArkWeb 拦截该源的请求并读取 HAP 的 `rawfile/nsh-web/`，按实际产物返回 MIME。Wasm 使用 `application/wasm`，ES 模块使用 `text/javascript`，缺失文件返回 `404`。
- 业务连接使用 WSS，手机通过 Noise IK 与工作台进行端到端加密通信。中继的证书需要由设备信任，WebSocket 握手须允许 `https://yi-code.invalid` 来源。ArkWeb 拦截外部页面导航并关闭多窗口，文件系统访问和 HTTP 混合内容均关闭。
- Stage 主窗口使用沉浸式布局，状态栏和导航栏透明，图标颜色跟随系统外观。ArkWeb 将背景延伸至上下系统栏，NSH 通过 `viewport-fit=cover` 和系统安全区为标题、列表末项及输入栏留出空间。软键盘弹出时 ArkWeb 调整内容视口。

## 本地验证

本机使用 DevEco Studio 26.0.0.851、Hvigor 6.26.8 和 SDK 26.0.0.105 构建未签名 HAP。包内 47 个 Web 文件的 SHA-256 与 `mobile/.nsh/out/web/yi-code` 对应文件一致。HAP 元数据记录了最低 API 12 和目标 API 26。

HarmonyOS 7.0.0.107（API 26，x86_64）模拟器直接安装并启动了未签名 HAP，显示 yi-code 的「连接工作台」页，状态栏和手势条可见。同一模拟器中的临时探针确认了 Wasm 流式编译、ES 模块执行、HTTPS 跨域请求成功、HTTP 被拒绝，以及外部链接和新窗口链接均留在本地页面。PLR-AL30 真机覆盖安装后已验证工作台连接、竖屏浅色模式下的状态栏与手势条布局，以及新建会话输入框的软键盘避让。API 12 设备仍待实测。
