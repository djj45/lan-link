# 局域网手机控制电脑（LAN Control）开源调研与从零开发架构方案

> 更新日期：2026-12-18  
> 目标：在同一 Wi-Fi（无外网依赖、零云服务器）环境下，通过手机低延迟、安全地控制电脑。

> 本文记录早期方案。当前版本的连接协议、前向保密范围和升级方法见[安全更新与升级说明](./security-and-upgrade.md)。

---

## 一、现有主流开源方案全景调研

围绕“同一 Wi-Fi 手机控电脑”，开源社区已演化出 **四大主流技术流派**。不同流派在手机端安装门槛、协议复杂度、功能边界和研发成本上差异显著：

### 1. 四大流派核心对比矩阵

| 流派 | 代表开源项目 | 手机端形态 | 发现与配对机制 | 传输与通信协议 | 核心能力边界 | 优劣势评估 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **A. 免安装扫码 Web 遥控器** | [`Unrud/remote-touchpad`](https://github.com/Unrud/remote-touchpad)<br>[`sujandumaru/remote-kbm`](https://github.com/sujandumaru/remote-kbm)<br>[`Adytm404/ownremote`](https://github.com/Adytm404/ownremote) | **手机浏览器 / PWA**<br>（0 安装，相机扫码即用） | 桌面端展示含局域网 IP + 一次性密钥的二维码 | HTTP 托管静态前端 + **WebSocket** 实时传输事件 | 触控板手势、键盘输入、多媒体音量控制 | **优势**：体验链路最短（扫码 2 秒开控），天然跨 iOS/Android，最适合从零自研快速成型。<br>**劣势**：受浏览器沙箱限制，无法常驻手机后台监听系统事件。 |
| **B. 双端原生生态协同** | [`KDE/kdeconnect-kde`](https://github.com/KDE/kdeconnect-kde)<br>[`localsend/localsend`](https://github.com/localsend/localsend)（发现/信任模型参考） | **原生/跨端 App**<br>（Kotlin / Swift / Flutter） | UDP 广播（`1716`）/ 多播（`224.0.0.167:53317`）+ mDNS + 手动 IP 兜底 | TCP + **TLS 自签名 X.509 证书双向指纹绑定 (TOFU)**，JSON 插件包 + 独立二进制文件流 | 触控板、键盘、MPRIS 媒体控制、双向剪贴板、文件互传、预设命令、通知同步 | **优势**：协议扩展性最强，支持手机锁屏/后台保活与物理音量键翻页。<br>**劣势**：必须同时维护桌面端 + iOS + Android 三端，iOS 分发与后台限制高。 |
| **C. 实时画面串流 + 反控** | [`H-M-H/Weylus`](https://github.com/H-M-H/Weylus)<br>[`rustdesk/rustdesk`](https://github.com/rustdesk/rustdesk)（Direct IP 模式）<br>[`LizardByte/Sunshine`](https://github.com/LizardByte/Sunshine) + Moonlight<br>[`pavlobu/deskreen`](https://github.com/pavlobu/deskreen)（仅投屏） | 浏览器（Weylus/Deskreen）或原生 App（RustDesk/Moonlight） | 二维码 URL（Weylus/Deskreen）或 mDNS + PIN 码证书配对（Sunshine） | **Weylus**：FFmpeg H.264 -> WS 二进制 -> 浏览器 MSE + PointerEvents 回传<br>**Sunshine**：RTP/UDP 视频 + ENet 控制 | 实时查看电脑屏幕/窗口 + 触屏绝对坐标点击、手写笔压感、远距离盲操 | **优势**：不在电脑屏幕视野内（如躺床上/隔壁房间）也能完整操作。<br>**劣势**：跨平台屏幕采集 + 硬件编解码管线复杂度高一个数量级；手机小屏点按 PC 桌面不如虚拟触控板精准。 |
| **D. 自定义快捷宏面板** | [`Macro-Deck-App/Macro-Deck`](https://github.com/Macro-Deck-App/Macro-Deck)<br>[`OliveTin/OliveTin`](https://github.com/OliveTin/OliveTin) | Web 浏览器或配套 App | mDNS (`_macrodeck._tcp`) 或固定局域网 URL | REST + **WebSocket JSON** 双向状态同步 | 九宫格快捷按钮（锁屏、切歌、窗口切换、OBS 控制、触发预设脚本） | **优势**：极度契合手机小屏单手盲操，状态实时回显（如当前静音状态/音量百分比）。<br>**劣势**：通常缺乏高频指针触控板能力，适合作为插件模块融入主架构。 |

---

### 2. 重点标杆项目源码级架构拆解（可借鉴精华）

1. **`Unrud/remote-touchpad`（Go 单二进制 + Web PWA 标杆）**
   - **极简分发**：将前端 HTML/CSS/JS 编译期内嵌到单一可执行文件中，无需部署外部 Web 服务器。
   - **免证书警告鉴权**：局域网 IP 无法申请公网 CA 证书，若强开自签名 HTTPS 会导致手机 Safari/Chrome 弹出多层高危拦截警告甚至阻断 WebSocket。该项目通过 `http://<ip>:<port>#<secret>`（利用 URL Fragment 不随普通 HTTP 请求头外泄的特性）配合握手挑战校验，兼顾扫码秒开与防未授权接入。
   - **跨平台输入抽象**：独立封装 `inputcontrol` 层，分别对接 Windows Win32 API、macOS CoreGraphics (`CGEvent`)、Linux X11 及 Wayland `xdg-desktop-portal` (`RemoteDesktop`)。

2. **`KDE Connect`（插件化协议与安全配对标杆）**
   - **统一报文信封 (`NetworkPacket`)**：所有功能消息均采用统一结构 `{ id, type, body, payloadSize?, payloadTransferInfo? }`，例如 `kdeconnect.mousepad.request`、`kdeconnect.mpris`、`kdeconnect.runcommand`。新增控制能力无需改动底层传输层。
   - **TOFU（首次信任）设备管理**：首次配对经用户确认后持久化设备标识与密钥，后续同一 Wi-Fi 重连无需重复确认，且桌面端可随时解除单个设备的授权。

3. **`H-M-H/Weylus` & `RustDesk`（Rust 高性能桌面系统集成标杆）**
   - 证明了 **Rust** 在跨平台桌面底层控制领域的成熟度：高频鼠标事件通过 WebSocket 传输至 Rust 后端再注入 OS 内核/图形子系统，端到端局域网延迟可稳定在 **2~5 ms** 以内，远优于脚本语言轮询方案。

---

## 二、从零自研必须避开的 4 个工程深坑

在复盘上述开源项目的 Issue 区与实现细节后，从零开发时必须在架构设计阶段提前解决以下 4 个核心痛点：

### 1. 局域网 HTTPS 自签名红屏拦截 vs 明文裸奔风险
- **问题**：手机浏览器访问 `https://192.168.x.x` 自签证书体验极差；但若无鉴权明文传输，同一公共/宿舍 Wi-Fi 下的其他设备扫端口即可恶意控制电脑，且浏览器非 HTTPS 环境下原生的 `window.crypto.subtle` 会被禁用（非 Secure Context）。
- **解法**：
  - **连接层**：采用 `HTTP + WS` 保障 **扫码 0 警告直达**；
  - **鉴权层**：桌面端生成带短效一次性配对码（OTP Token）的二维码，手机首次扫码交换生成长期 `DeviceToken`（桌面端可配置“新设备需弹窗确认”或“扫码直接信任”），所有控制帧携带会话鉴权；
  - **加密层（可选开启）**：对键盘密码输入、剪贴板等敏感通道，使用纯 JS/WASM 实现的 `@noble/ciphers`（XChaCha20-Poly1305 + X25519 ECDH 密钥协商），不依赖浏览器 `crypto.subtle`，在普通局域网 HTTP 下同样实现端到端加密。

### 2. 多虚拟网卡干扰与路由器 AP 隔离
- **问题**：安装了 Docker、代理软件（TUN 模式 `198.18.x.x`）、虚拟机（VMware/Parallels）的电脑存在大量虚拟网卡，盲目取第一个 IP 会导致手机根本连不上；部分校园网/访客 Wi-Fi 开启了 **AP 隔离（客户端隔离）** 或屏蔽 UDP 广播。
- **解法**：
  - 网卡筛选算法：自动剔除回环、链路本地（`169.254.x.x`）、代理 Fake-IP（`198.18.0.0/15`）及常见虚拟接口前缀（`utun`、`docker`、`veth`、`vmnet`、`vboxnet`），优先展示物理 Wi-Fi/以太网私有网段（`192.168.x.x` / `10.x.x.x` / `172.16-31.x.x`），并支持在桌面端一键切换网卡或展示多候选地址。
  - 同时广播 **mDNS (`_lancontrol._tcp.local.`)**：即使路由器 DHCP 重分配了电脑 IP，手机端收藏的 PWA 页面也可通过 `.local` 域名尝试自动寻址。
  - 内置连通性自检提示：若握手超时，引导排查“电脑系统防火墙拦截”或“路由器开启了访客网络 AP 隔离”。

### 3. 手机浏览器手势冲突与中文输入法（IME）吞字问题
- **问题**：
  - 手机网页上下滑动默认触发浏览器下拉刷新/橡皮筋滚动，双指滑动触发网页缩放；
  - 手机软键盘输入中文拼音时，`keydown` 事件拿到的 `keyCode` 全是 `229`（IME 组合态），按传统物理键码转发会导致无法输入中文。
- **解法**：
  - **触控板手势引擎**：触控容器声明 `touch-action: none; overscroll-behavior: none; user-select: none;`，基于 `Pointer Events` 编写独立手势状态机（单指带加速度曲线移动、单指轻触左键、双指轻触右键、双指平滑像素滚动、双击长按拖拽锁定 Drag-Lock）。
  - **双模键盘设计**：
    1. **文本输入区**：基于隐藏/半透明 `<textarea>` 正确处理 `compositionstart` / `compositionend` 与 `input` 事件，完整支持手机中文拼音、九宫格、手写与语音转文字整句上屏（电脑端调用 Unicode 文本注入接口）；
    2. **修饰键与快捷键栏**：独立渲染 `Esc`、`Tab`、`Ctrl`、`Cmd/Win`、`Alt`、方向键、`Backspace`、`Enter` 等虚拟物理键（支持 `Cmd/Ctrl` 锁定态组合按键，如手机点 `Cmd` + `W` 关闭电脑窗口）。

### 4. 现代桌面操作系统的权限与沙箱约束
- **macOS**：调用 `CGEventPost` 注入键鼠事件必须获得 **辅助功能（Accessibility）** 权限；桌面端启动时必须调用 `AXIsProcessTrustedWithOptions` 检测并一键拉起系统设置授权引导，否则事件会被系统静默丢弃。
- **Windows**：必须开启 `Per-Monitor DPI Awareness V2` 避免缩放屏指针漂移；标准用户权限进程受 **UIPI（用户界面特权隔离）** 限制，无法点击任务管理器或 UAC 提权窗口（UI 需给出清晰的状态提示，支持按需管理员模式启动）。
- **Linux**：需同时兼容 X11 (`XTest`) 与现代 Wayland（通过 `libei` / `xdg-desktop-portal` 的 `RemoteDesktop` 接口授权）。

---

## 三、推荐方案设计：微内核 Host + 免安装扫码 PWA（预留原生协议无缝升级）

结合“从零开发、体验丝滑、架构可持续演进”的目标，推荐采用 **“单一轻量桌面端守护进程 + 内嵌免安装移动端 PWA + 插件化双向协议”** 架构：

### 1. 整体架构拓扑

```
┌─────────────────────────────────────────┐          同一 Wi-Fi (LAN)          ┌──────────────────────────────────────────┐
│            手机端 (Mobile PWA)           │                                   │            电脑端 (Desktop Host)          │
│  [零安装：相机扫码秒开 / 可添加到主屏幕]   │  1. HTTP 拉取内嵌静态 PWA + OTP校验  │  ┌────────────────────────────────────┐  │
│                                         │ ────────────────────────────────► │  │ 托盘/配置窗口 (二维码 / 设备管理 / 权限)│  │
│  ┌───────────┬───────────┬───────────┐  │                                   │  └──────────────────┬─────────────────┘  │
│  │ 多指触控板 │ 双模键盘   │ 快捷宏面板 │  │  2. WebSocket 全双工低延迟通道     │                     ▼                    │
│  │ (加速度)   │(中文+热键)│(媒体/锁屏)│  │ ◄═══════════════════════════════► │  ┌────────────────────────────────────┐  │
│  ├───────────┴─────┬─────┴───────────┤  │   • 高频指针帧：紧凑二进制 (9~12B)   │  │ 核心网关 (Auth / Session / Router)  │  │
│  │ 剪贴板 & 传文件  │ 按需画面预览(选) │  │   • 控制/状态帧：Typed JSON Envelope│  └──────────────────┬─────────────────┘  │
│  └─────────────────┴─────────────────┘  │                                   │                     ▼                    │
└─────────────────────────────────────────┘                                   │  ┌────────────────────────────────────┐  │
                                                                              │  │   能力插件接缝 (capabilities/*)     │  │
                                                                              │  │ • mouse • keyboard • media • deck  │  │
                                                                              │  │ • clipboard • file_drop • screen   │  │
                                                                              │  └──────────────────┬─────────────────┘  │
                                                                              │                     ▼                    │
                                                                              │  ┌────────────────────────────────────┐  │
                                                                              │  │ OS 适配层 (macOS / Win / Linux)    │  │
                                                                              │  └────────────────────────────────────┘  │
                                                                              └──────────────────────────────────────────┘
```

### 2. 技术栈选型对比与推荐

| 维度 | **方案一（强烈推荐）：Rust (Axum + Enigo) + Tauri v2 + React/Preact PWA** | **方案二（全栈 TS 极速迭代）：Node.js + Fastify/ws + Koffi/nut.js + Electron** | **方案三（纯后端 CLI/托盘极简风）：Go + Gorilla/ws + 原生 CGO 绑定 + Web PWA** |
| :--- | :--- | :--- | :--- |
| **安装包体积** | **5 ~ 10 MB**（单文件内嵌手机端静态资源） | 120 ~ 180 MB（含 Chromium 内核） | 8 ~ 15 MB（单二进制 `go:embed`） |
| **内存与延迟** | 常驻内存 < 25 MB，输入注入延迟 **~1 ms** | 常驻内存 150 MB+，GC 偶发微抖动 | 常驻内存 ~20 MB，延迟 **~1-2 ms** |
| **跨平台生态** | `enigo`（键鼠）、`mdns-sd`（发现）、`arboard`（剪贴板）、`xcap`/`pinray`（后续扩展屏幕采集）均极成熟 | 前后端同构 TypeScript，UI 开发快，但 `nut.js` 开源版维护分化，底层常需自己写 `koffi` FFI | 参考 `Unrud/remote-touchpad`，网络并发极稳，但桌面设置窗口与跨平台 C 交叉编译稍繁琐 |
| **后续做屏幕串流** | **极佳**（可直接复用 RustDesk / Weylus 同源生态） | 一般（依赖 Electron `desktopCapturer` WebRTC） | 中等（需 CGO 绑 FFmpeg / 原生采集） |

### 3. 混合双通道协议设计（兼顾极致流畅与可读扩展）

为了既让触控板达到 60~120Hz 零卡顿跟手度，又让宏按钮、剪贴板、媒体状态具备高可读扩展性，WebSocket 采用 **二进制快通道 + JSON 控制通道** 混合帧：

- **高频二进制帧（Binary Frame，用于 `pointer_move` / `scroll`）**：
  - 仅 9 字节：`[1B OpCode][2B int16 dx][2B int16 dy][4B uint32 seq/dt]`，零 JSON 序列化开销，弱 Wi-Fi 下也不积压队列。
- **结构化控制帧（Text JSON Frame，对齐 KDE Connect 插件思想）**：
  ```json
  {
    "id": "req_1042",
    "cap": "keyboard",
    "action": "shortcut",
    "payload": { "modifiers": ["meta"], "key": "Space" }
  }
  ```
  每个能力域（`mouse`, `keyboard`, `media`, `deck`, `clipboard`, `system`）独立注册在 `capabilities/` 目录下，互不耦合。

---

## 四、分阶段实施路线图（Roadmap）

### Phase 1：MVP 核心闭环（预计 1~2 个开发周期）
- [ ] **局域网服务与扫码配对**：智能网卡 IP 识别 + 终端/窗口二维码展示 + 一次性 Token 换发设备会话 + 心跳与断线秒级重连。
- [ ] **丝滑触控板引擎**：支持指针加速度曲线、单指轻点（左键）、双指轻点（右键）、双指平滑滚动、双击拖拽锁定、灵敏度调节。
- [ ] **双模键盘**：中文输入法（拼音/语音）整词直传 + 独立功能修饰键条（`Esc`/`Tab`/`Ctrl`/`Cmd`/`Alt`/方向键）。
- [ ] **系统权限自检**：macOS 辅助功能权限检测与引导（Windows DPI 感知适配）。

### Phase 2：日常主力遥控台（预计 2~4 个开发周期）
- [ ] **多媒体与系统快捷面板（Deck）**：音量滑块/静音、上一曲/播放暂停/下一曲、锁屏/息屏、PPT 演示全屏翻页模式、自定义快捷键九宫格。
- [ ] **双向剪贴板与快传**：手机复制一键粘贴到电脑光标处、电脑复制推送到手机、手机相册图片/文件局域网直传电脑下载目录。
- [ ] **桌面端轻量托盘 UI**：常驻菜单栏/系统托盘，随时弹出二维码、查看当前连接手机、一键断开/拉黑陌生设备、开机自启。

### Phase 3：进阶扩展（按需选做）
- [ ] **按需屏幕画面回传**：
  - *轻量省电模式*：跟随鼠标光标周围区域或全屏 5~15 FPS 动态 WebP 差异帧（无需复杂视频编解码，躺床上点对话框足够用）；
  - *高性能模式*：`ScreenCaptureKit` / `DXGI` + H.264 WebRTC / MSE 低延迟桌面串流。
- [ ] **原生手机端扩展**：由于底层协议已完全解耦，未来若需“锁屏物理音量键翻页”或“后台自动同步剪贴板”，可直接用 Flutter 编写手机端接入同一套 WebSocket 协议，桌面端无需重写。

---

## 五、主要参考信源（Primary Sources）

1. **remote-touchpad** (Go + WebSocket 跨平台浏览器触控板): https://github.com/Unrud/remote-touchpad
2. **KDE Connect** (局域网 UDP 1716 发现 + TLS 证书配对 + 插件化协议): https://github.com/KDE/kdeconnect-kde
3. **Weylus** (Rust + WebSocket + MSE H.264 浏览器屏幕镜像与输入注入): https://github.com/H-M-H/Weylus
4. **RustDesk** (Rust 远程桌面 Direct IP 局域网直连、`enigo` 输入与屏幕采集架构): https://github.com/rustdesk/rustdesk
5. **Sunshine** (mDNS 发现 + TLS PIN 配对 + RTP/ENet 超低延迟局域网串流): https://github.com/LizardByte/Sunshine
6. **Deskreen** (Electron + WebSocket 信令 + WebRTC 浏览器副屏投屏): https://github.com/pavlobu/deskreen
7. **Macro-Deck** (mDNS + REST/WebSocket 自定义局域网快捷宏面板): https://github.com/Macro-Deck-App/Macro-Deck
8. **LocalSend** (UDP 多播 `224.0.0.167:53317` + HTTP 兜底发现与证书指纹协议): https://github.com/localsend/localsend
9. **Enigo** (Rust 跨平台键鼠输入合成库，封装 `CGEvent` / `SendInput` / `libei` & X11): https://github.com/enigo-rs/enigo
10. **XCap** (Rust 跨平台屏幕与窗口采集库): https://github.com/nashaofu/xcap
