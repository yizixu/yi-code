# yi-code 移动端网关

网关通过 `yi.exe` 连接正在运行的 Windows 工作台。[手机配对步骤](../README.md#扫码连接工作台)

## SSH 桥接网关

云端 HTTPS 站点的根目录提供 `nsh package --target web -o .nsh/out/web` 生成的 `mobile/.nsh/out/web/yi-code/`。反向代理将 `/v1/*` 原样转发到云主机的 `127.0.0.1:18787`，保留 Authorization，禁止缓存。云主机需要 Bash 和允许反向转发的 SSH 服务。电脑使用 Node.js 22+ 和 OpenSSH，事先确认 `ssh gcp` 可以免交互登录自己的云主机。在 `mobile/` 运行 `npm ci --prefix gateway` 安装依赖。

### 随工作台启动

在工作台数据目录（默认 `%LOCALAPPDATA%\yi-code\data`）创建 `mobile-gateway.json`，将示例路径、HTTPS 地址和 SSH 别名换成本机实际值。`workspaces` 填具体工作区 ID，填 `*` 则允许配对设备访问全部项目、工作区和独立对话。

```json
{
  "node": "C:/Program Files/nodejs/node.exe",
  "bridge": "D:/code/yi-code/mobile/gateway/bridge.mjs",
  "origin": "https://dev.example.com:8443",
  "ssh": "gcp",
  "workspaces": "*"
}
```

重启桌面工作台后，网关随工作台启动。网关异常退出会自动重试，工作台退出会关闭它启动的网关和 SSH 隧道。移除配置文件并重启工作台即可关闭自动启动。

### 手动启动

```powershell
$yi = "$env:LOCALAPPDATA\Programs\yi-code\yi.exe"
node gateway/bridge.mjs --yi $yi --all-workspaces --ssh gcp --origin https://dev.example.com:8443
```

`--all-workspaces` 开放工作台的全部项目、工作区和独立对话，包含运行期间新增的工作区。若只授权一个工作区，用 `& $yi workspace list --json` 获取 ID，将 `--all-workspaces` 换成 `--workspace '工作区ID'`。两种模式都允许查看、新建会话和发送消息。

电脑上的 `127.0.0.1:8787` 提供业务接口，SSH 将云端回环端口转发到这里。`127.0.0.1:8788` 单独提供本机二维码和授权管理。SSH 隧道断线会自动重连。工作台使用自定义数据目录时，先在启动终端设置同一个 `YI_CODE_DATA_DIR`。

桥接网关在工作台数据目录的 `mobile-authorizations.json` 中保存工作台地址、工作区范围和令牌的 SHA-256 摘要。重启时恢复地址和授权范围匹配的授权，令牌在撤销前持续有效。一次性二维码仅在内存中保留 2 分钟，网关重启后失效。

## HTTP 接口

二维码是 `https://主机:端口/#pair=一次性码`，片段由客户端读取并清除。桥接网关的配对接口只校验一次性码，其余业务请求使用 `Authorization: Bearer <令牌>`。ArkWeb 可以先发送跨域 `OPTIONS` 预检。POST 使用 `Content-Type: application/json`，请求体上限为 64 KiB。错误响应使用 HTTP 4xx 或 5xx，响应体为 `{"error":"中文错误说明"}`。

| 方法和路径 | 请求体 | 状态和响应体 |
| --- | --- | --- |
| `POST /v1/pair` | `{code}` | `200` `{token}`，过期或重复兑换返回 `401` |
| `GET /v1/providers` | 无 | `200` `[{agent,name,model,effort,speed}]`，三个参数各为 `[{value,title}]` |
| `GET /v1/workspaces` | 无 | `200` `{projects:[{name,workspaces:[{id,name,status?}]}]}`，`status` 仅含非零的 `pending`/`running`/`unread` 计数 |
| `GET /v1/workspaces/:wid` | 无 | `200` `{id,name,project,sessions:[{id,name,agent,status,queued?,updatedAt?,error?}]}` |
| `GET /v1/workspaces/:wid/archived` | 无 | `200` 同工作区结构，列表仅含已归档会话，协助会话标记 `helper: true` |
| `POST /v1/workspaces/:wid/sessions/:id/archive` | `{action}`，取 `archive` 或 `restore` | `200` `{id,archived,warning?}`，恢复成功时可附带清理提示，工作台跳过归档时返回 `409` |
| `POST /v1/workspaces/:wid/sessions/:id/read` | `{}` | `200` `{id,status}`，清除该会话的未读回复状态并同步桌面端 |
| `GET /v1/workspaces/:wid/sessions/:id` | 无 | `200` `{id,name,agent,status,messages:[{role,text,truncated,timestamp?}]}` |
| `GET /v1/workspaces/:wid/sessions/:id/config` | 无 | `200` `{id,name,agent,status,version,editable,fields:[{field,current,options:[{value,title}]}]}` |
| `POST /v1/workspaces/:wid/sessions/:id/config` | `{version,field,value}` 或 `{action:"connect"}` | `200` 最新会话配置，配置冲突返回 `409` |
| `POST /v1/workspaces/:wid/sessions` | `{agent,name?,model?,effort?,speed?,text?}` | `201` `{id}` |
| `POST /v1/workspaces/:wid/sessions/:id/messages` | `{text}` | `200` `{state}` |
| `GET /v1/workspaces/:wid/sessions/:id/tasks` | 无 | `200` `{id,name,status,canSteer,activeTurnId,version,queue,approvals}` |
| `POST /v1/workspaces/:wid/sessions/:id/tasks` | `{version,action,message?}` | `200` `{accepted:true}`，状态变化或操作冲突返回 `409` |

目录使用工作台的项目显示名和工作区顺序，独立对话单列在「未关联项目」。`:wid` 取自目录中的工作区 ID。普通会话列表、详情和发送仅访问活动会话。归档和恢复按指定工作区的最新列表核验会话 ID 和状态，恢复协助会话会将其转为普通会话。`status`、`agent` 和发送回执的 `state` 沿用 CLI 的字符串。`timestamp` 为工作台提供的 RFC 3339 消息时间。

创建时传入 `/v1/providers` 返回的 `agent` 和各参数的 `value`。网关使用 `yi provider models` 重新核对选项，以 `yi session new --standalone` 创建独立会话。省略 `text` 时创建空会话，省略模型参数时使用工作台默认值。会话名称最多 80 个字符。

已有会话使用 `yi session show` 读取运行时选项。`editable` 为真时，每次提交一个 `model`、`effort` 或 `speed` 字段、对应的精确值和最新 `version`。网关在写入前复核工作区、状态、版本和选项，并从 `yi session config` 回执返回更新后的整组配置。离线会话可提交 `connect` 请求连接。

详情按时间顺序返回最近 60 条用户与助手消息，`role` 为 `user` 或 `assistant`。`truncated` 标记 CLI 是否截断了该条消息。历史尚未加载时，网关会后台连接会话并短暂等待。单次读取的状态取自工作区列表，订阅期间的状态取自引擎快照。

会话有待发消息时带 `queued` 数量。任务面板的 `queue` 返回消息 ID、文本预览、附件数和协作通知标记，`approvals` 只包含待审批操作标题。操作须携带最近一次读取的 `version`。中断、继续发送、在电脑打开待处理会话分别用 `cancel`、`resume`、`open`。移除、移到队首、插入当前轮分别用 `dequeue`、`move-to-front`、`steer`，并通过 `message` 指定队列消息 UUID。工作台接收操作后重新读取任务状态确认结果。

插话要求 `status` 为 `running`、`canSteer` 为真且 `activeTurnId` 为轮次 UUID。任务版本包含能力与轮次，网关把核验过的 UUID 通过 `--turn` 交给工作台，换轮后提交会被拒绝。

## 页面同步

运行同一版本的宿主、`yi`、网关和移动端。网关通过 `yi session watch-list` 订阅目录或指定工作区的内存版本，先订阅再读列表。版本变化时才重新查询该范围并比较手机可见字段。会话使用 `yi session watch <id> --history` 获取宿主快照，未加载的历史按需从宿主读取。任务和配置分别关注轮次、队列、审批及配置版本。它们的操作 `version` 独立于同步游标。

对上表中的目录、工作区、归档、会话、任务和配置 GET 请求，首读携带 `X-Yi-Sync: start`，响应含完整页面及 `cursor`。后续在相同路径传入上次成功应用的游标。网关最多等待 20 秒，静默超时返回空的 `204`，客户端沿用游标续订。反向代理需要转发该请求头并允许超过 20 秒的响应等待。网关回包前再次验证授权。

- 响应含 `base` 时，要求它与本地游标相同。目录和会话列表从 `offset` 开始删除 `remove` 项，在该处插入返回的 `projects` 或 `sessions`。
- 会话从旧窗口头部丢弃 `drop` 条、保留接下来的 `keep` 条。若有 `append`，将它拼到下一条旧消息的末尾并保留该条，再拼接返回的 `messages`。其余旧消息移除。会话摘要取自当前响应。
- 无 `base` 时使用完整快照。任务和配置在内容变化时整体替换。网关进程重启或基线过期后，客户端通过快照重新建立基线。
- 同一路径共享引擎订阅，最后一位读者离开 3 秒后释放。每个页面仅发起一个等待请求，收到变化后间隔 100 毫秒续订。断线后按 1 至 16 秒指数退避重连，切到后台时取消等待。

## 测试

```powershell
node --test mobile/gateway/*.test.mjs
```

测试覆盖鉴权、ArkWeb 预检、工作区隔离、历史加载、请求体限制、新建和发送。测试使用 CLI 替身，发送流程会检查消息只通过临时文件交给 CLI 以及文件已清理。
