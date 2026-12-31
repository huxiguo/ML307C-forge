# GB05 Forge · Aboot 烧录工作台

> 选一个固件 ZIP，点一下开始，剩下的交给它。
>
> 基于**自研原生 ASR Aboot 协议引擎**的现代化桌面烧录工具（Tauri 2 + Vue 3 + TypeScript）。
> 不再依赖 `aboot.dll`、`adownload.exe` 或 ASR 原版工具。

![界面预览](docs/screenshots/ui-running.png)

## 特性

- **原生协议栈**：SMUX 串口握手、类 fastboot 命令、BTPA 分区表、Android sparse 转换与
  `max-download-size` 切块、AT 回退、多设备会话全部用 Rust 实现；不加载任何厂商 DLL。
- **两步操作**：选择固件 ZIP → 点击开始烧录；设备进入下载模式后自动接管，无需手点连接。
- **现代化 UI**：暗色「熔炉」主题、玻璃质感面板、渐变主按钮、分区比例图、克制的动效。
- **清晰日志**：分级着色（信息 / 成功 / 警告 / 错误 / 调试）、按 COM 标记来源、搜索与级别过滤、自动滚动、复制、导出 `.log`。
- **专业控制**：开发模式勾选烧录命令分组（组联动、组 0 强制、`productionOnly` 锁定）、USB/UART 模式、AT 回退、完成后重启/启动、波特率、保存日志。
- **多设备**：USB 多台设备并行烧录（每台独立进度与状态），支持保存端口顺序（training.json）。
- **引擎进程隔离**：引擎运行在独立的 `--engine-host` 子进程里，串口/设备线程与 WebView2 隔离；主进程通过 JSON Lines 管道通信。
- **浏览器预览**：无 Tauri 环境下也可打开 UI，使用模拟引擎演示完整烧录流程（`?demo=running`）。

## 快速开始

### 环境

- Windows 10/11 x64
- Node.js ≥ 20、pnpm ≥ 9
- Rust ≥ 1.94（MSVC toolchain）、Tauri 2 构建依赖（WebView2 Runtime）

### 开发运行

```powershell
pnpm install
pnpm tauri dev
```

### 构建安装包

推荐直接在项目根目录运行一键打包：

```powershell
pnpm package:win
```

该命令会先构建，再把安装包和便携版统一放到 `release/`，不需要再到 `target` 里找：

- `release/GB05-Forge-1.0.0-x64-setup.exe`：NSIS 安装包（推荐给普通用户）
- `release/GB05-Forge-1.0.0_x64_en-US.msi`：MSI 安装包
- `release/GB05-Forge-1.0.0-x64-portable.zip`：便携版压缩包
- `release/GB05-Forge-1.0.0-portable/`：解压后的便携版目录
- `release/GB05-Forge-1.0.0-SHA256SUMS.txt`：上述文件的校验值

以后发版时，同时修改 `package.json`、`src-tauri/Cargo.toml` 和
`src-tauri/tauri.conf.json` 中的版本号，再运行一次该命令即可；发布到 GitHub/Gitee 时上传
`release/` 根目录里的安装包、便携版 ZIP 和校验文件。

只构建、不整理到 `release/` 时仍可运行：

```powershell
pnpm tauri build
```

产物：

- MSI：`src-tauri/target/release/bundle/msi/GB05 Forge_1.0.0_x64_en-US.msi`
- NSIS 安装包：`src-tauri/target/release/bundle/nsis/GB05 Forge_1.0.0_x64-setup.exe`
- 便携版：把 `gb05-forge.exe` 与 `resources/`（USB 驱动）放在同一文件夹即可直接运行；
  执行一键打包后可直接使用 `release/GB05-Forge-1.0.0-portable/`（仅含 USB 驱动，不再包含引擎 DLL）。
- 安装包/便携版运行时都会启动 `--engine-host` 引擎宿主子进程（无窗口），任务管理器中会看到
  两个 `gb05-forge.exe`，属正常现象。

### 浏览器预览（模拟引擎）

```powershell
pnpm dev
# http://localhost:1420/
# http://localhost:1420/?demo=ready
# http://localhost:1420/?demo=running
```

## 部署到一台全新电脑

新电脑**不需要事先安装 ASR 驱动，也不需要 `aboot.dll`**：烧录协议引擎已内置在应用中，
USB 驱动放在安装包内（安装后位于应用目录的 `resources\` 下）；驱动在首次使用时通过应用内
的「驱动」按钮安装一次即可，之后不再需要。也不需要安装 ASR 原版烧录工具、Node.js、Python、
VC++ 运行库等任何东西。

1. **安装应用**：用 `GB05-Forge-1.0.0-x64-setup.exe`（约 3.4 MB，NSIS）。
   Windows 11 自带 WebView2；Windows 10 正常更新过也自带，若确实缺失，安装器会联网自动补齐
   （只需能上网，不用手动装）。
2. **首次安装 USB 驱动（仅一次，需要管理员）**
   设备按住下载键上电 → 插入电脑 → 打开应用右上角「驱动」→ 在 ASR 驱动安装器里点安装
   （会弹出 UAC）→ 安装完成后重新插拔设备。
   设备管理器出现 `ASR Serial Download Device (COMx)` 即驱动成功。
   > 驱动已通过 Microsoft WHQL 签名，可在 Secure Boot / 内存完整性开启的 Windows 10/11 上安装。
   > 也可以先把 `resources\drivers\DrvInstaller_x64.exe` 单独拷到目标电脑安装，再装本应用。
3. **开始烧录**：选择固件 ZIP → 点「开始烧录」→ 按提示让设备进入下载模式。

注意事项：

- 系统要求：**Windows 10 / 11 x64**（不支持 32 位系统、Windows 7/8）。
- 唯一硬性门槛是**管理员权限**：驱动安装需要写系统驱动库；没有管理员的管控电脑无法识别烧录口。
- 应用与安装包**未做代码签名**，新电脑首次运行可能被 SmartScreen 拦截：
  点「更多信息 → 仍要运行」即可；企业批量部署建议使用组策略放行或购买代码签名证书。
- 安全软件（360/火绒等）可能提示「驱动安装」或「程序自我启动」，均属正常，请放行。
- 安装包建议用 NSIS（默认按当前用户安装，应用安装本身不需要管理员）；MSI 为 per-machine 安装。

## 使用说明

1. **首次使用：安装 USB 驱动**
   设备进入下载模式后，电脑应出现 `ASR Serial Download Device` / `Arom Usb Boot Port` 串口。
   若未识别，点击界面顶部「驱动」按钮运行 `DrvInstaller_x64.exe`（随应用附带）。
2. **选择固件包**：点击「选择 ZIP 包」或把 `.zip` 拖进窗口。
   解析成功后会显示产品、版本、BootROM 版本、命令清单与分区布局。
3. **点击「开始烧录」**：引擎开始监听串口。
4. **让设备进入下载模式**：按住 `USB_DOWNLOAD`（或 `UART_DOWNLOAD`）键不松，同时上电 / 复位。
   工具识别到 COM 口后会自动启用并开始写入；日志里能看到 `new device arrived`、`enabling device`、`fire device`、逐分区 `Erasing / Writing / OK`。
5. **完成后**：设备状态变为「已完成」，日志出现 `all finished. total time: xx.xxx s`。
   若勾选「完成后重启」，工具会在 `complete` 后直接发送原始 `AT+RESET` 命令；只有观察到
   设备端口断开、确认发生复位后才算成功。

> 不想按键？勾选「AT 回退」后，工具会向已开机的设备发送 `AT$MYDOWNLOAD=1` / `AT+QDOWNLOAD=1`
> 尝试让设备自行重启进入下载模式；待设备重新枚举为 BootROM 口后自动接管。

## 选项说明

| 选项 | 默认 | 说明 |
| --- | --- | --- |
| 生产模式 | 关 | 执行全部命令（含 `productionOnly`）；开发模式下可选择命令分组。 |
| 仅 USB 设备 | 开 | 开：只显示并自动接管通过 USB 身份识别的 ASR BootROM 口，无关 COM/CH340 串口不会成为设备；关：未知 UART/USB 串口会先做 SMUX 协议握手，成功后才进入设备列表。 |
| 自动启用 | 开 | 设备出现后自动接管烧录；关闭后需在设备卡片上手动点「启用」。 |
| AT 回退 | 关 | 对已开机设备发送 AT 命令尝试进入下载模式。 |
| 完成后重启 | 关 | 烧录成功后向当前串口直接发送 `AT+RESET\r\n`，等待端口断开确认复位；3 秒内未断开则报失败。下拉框可选「无动作 / 重启 / 启动系统」。 |
| 波特率 | 115200 | UART 模式使用；「仅 USB 设备」开启时禁用。 |
| 显示日志 | 开 | 关闭后日志控制台不追加新日志（不影响引擎）。 |
| 保存日志 | 关 | 会话结束后把日志保存为 `.log` 文件。 |

### 生产设备编号

烧录前在「烧录设置 → 设备编号」填写 6 位固定前缀（2 位年份 + 4 位批次），并为每个
串口配置独立的六位流水号闭区间，例如 `COM3 = 000000～100000`、
`COM4 = 100001～200000`。最终号码为 `YYBBBBSSSSSS`，必须是 12 位纯数字。

- 设备进入烧录并开始一次串口握手尝试时取号；断线重连、握手/烧录失败后再次尝试也会
  消耗下一个号码。同一次已建立会话中的协议重发不取号。
- 某串口首次匹配后，号段绑定到其 USB 物理位置；后续该口 COM 号变化仍沿用原号段。
- 每次实际写入的号码在固件之后、重启之前烧入独立 `devcfg` 裸分区。工具不保存设备与
  号码的对应历史；关闭软件后归零，同一运行期间重复点击开始则继续递增。
- 号段为闭区间，到段尾的最后一个号码仍可使用；下一次尝试提示用完并停止。修改号段
  配置会从新配置的起点重新计数。当前运行的两个启用号段不得重叠。
- 仅支持包含 `raw / 4096 字节 / vstart=0x80356000` 的 `devcfg` 分区的新版固件包。
  编号由工具在内存中生成，不修改共享固件 ZIP，因此多设备并行时各口使用自己的号码。

**烧录清单勾选规则**（开发模式）：

- 组 `0`（BootROM 探测、preboot/flasher 引导、分区表下发）强制执行，不可取消；
- `productionOnly` 命令（如 `nvm`、`factory_a/b`、`fuse` 等）在开发模式下锁定不执行，避免误擦出厂校准区；
- 其余命令按分组联动，未勾选的分组会以 `disabledGroups` 传给引擎；引擎自动扣减被跳过步骤的进度权重。

## 界面结构

```
┌──────────────────────────────────────────────────────────────────────┐
│ GB05 FORGE  烧录工作台                引擎状态 · 驱动 · 版本          │
├───────────────┬──────────────────────────────────────────────────────┤
│ 固件包         │ 烧录舞台：阶段、全局进度、开始/停止、设备卡片         │
│ 烧录设置       │ Tabs：烧录清单 | 分区布局                            │
├───────────────┴──────────────────────────────────────────────────────┤
│ 运行日志：级别过滤 · 搜索 · 自动滚动 · 复制 · 导出 · 展开              │
└──────────────────────────────────────────────────────────────────────┘
```

- **分区布局**：按 `partitions` 事件中的真实地址/容量绘制 16MB Flash 比例图，悬停查看起止地址。
- **设备卡片**：显示 COM、顺序、状态（连接中 / 在线 / 烧录中 / 已完成 / 失败）、单设备进度与总进度。
- **日志级别**：`failed/error` → 错误；`WARN` → 警告；`successfully/OKAY/all finished` → 成功；`#=>`/preboot/flasher → 调试；其它 → 信息。

| 固件就绪 | 烧录完成 |
| --- | --- |
| ![就绪](docs/screenshots/ui-ready.png) | ![完成](docs/screenshots/ui-success.png) |

| 分区布局 | 日志展开 |
| --- | --- |
| ![分区](docs/screenshots/ui-partitions.png) | ![日志](docs/screenshots/ui-log-expanded.png) |

## 技术架构

```
src/                               Vue 3 前端（App、组件、设计系统、bridge、mock 引擎）
src/lib/bridge.ts                  Tauri IPC / 浏览器 mock 统一接口
src-tauri/src/lib.rs               Tauri 命令、事件映射、引擎宿主启动/退出
src-tauri/src/engine_client.rs     主进程侧宿主客户端（JSON Lines 管道）
src-tauri/src/engine_host.rs       --engine-host 子进程主循环
src-tauri/src/engine.rs            原生引擎：设备监听/自动启用/AT 回退/会话管理/事件
src-tauri/src/session.rs           download.json 过滤、进度权重、命令执行器、单设备会话
src-tauri/src/fastboot.rs          类 fastboot 命令/响应协议客户端
src-tauri/src/smux.rs              SMUX 帧编解码、握手状态机、连接线程、mock 设备
src-tauri/src/serial.rs            串口枚举/定位/读写传输、内存管道
src-tauri/src/package.rs           ZIP 固件包解析与镜像读取
src-tauri/src/ptable.rs            BTPA 分区表解析
src-tauri/src/sparse.rs            Android sparse 构建与 resparse 切块
src-tauri/src/events.rs            事件回调 JSON
src-tauri/resources/                USB 驱动（MUSBSer）；sdk/ 为历史参考头文件（不打包）
docs/protocol.md                   逆向得到的协议细节与本实现差异
docs/engine-integration.md         原生引擎集成、事件契约与测试说明
```

引擎运行在独立宿主进程（`gb05-forge.exe --engine-host`）：设备/串口线程与 WebView2 隔离，
异常不会拖垮界面，主进程只负责 UI 与事件转发。

事件流：

```
原生引擎回调(JSON) ──► engine-host 进程 stdout
        ──► engine_client（主进程读取线程）──► app.emit("aboot-event")
        ──► 前端事件总线
              ├─ log → 日志控制台
              ├─ device-new/change → 设备卡片
              ├─ download-start/stop → 状态机
              └─ engine-down → 引擎异常提示 + 状态刷新
```

- 事件在引擎线程触发；宿主进程立即写管道，主进程读取线程只做解析与转发，不阻塞。
- `open_package` 直接解析 ZIP 并返回 commands/partitions；不再依赖 DOWNLOAD_INIT 事件。
- 进度：设备事件 `progress` 为累计权重，UI 用 `progress / Σ选中步骤 weight` 换算百分比。
- 协议细节、命令顺序、包格式、sparse 规则与本实现差异见 [`docs/protocol.md`](docs/protocol.md)；
  模块/事件/测试说明见 [`docs/engine-integration.md`](docs/engine-integration.md)。

## 常见问题

**Q：提示「引擎未加载」？**
内置引擎运行在 `--engine-host` 子进程中；请先点「重新检测」或重启应用。若仍失败，查看应用日志中的 `[engine-host]` 行（引擎启动/包解析错误会带原因）。不再需要 `aboot.dll` 或 `GB05_ABOOT_DLL` 环境变量；`GB05_DISABLE_ENGINE=1` 可诊断性跳过引擎。

**Q：设备管理器里出现未知 USB 设备？**
安装驱动：`src-tauri/resources/drivers/DrvInstaller_x64.exe`（或界面顶部「驱动」按钮），完成后重新插拔设备。

**Q：点了开始但一直等待设备？**
- 确认设备已按住下载键再上电/复位；
- 确认 USB 连接正常，设备管理器出现 `ASR Serial Download Device` / `Arom Usb Boot Port`；
- UART 接线时关闭「仅 USB 设备」，并确认波特率匹配；
- 已开机设备可尝试勾选「AT 回退」；
- 查看日志是否有 `打开串口失败` / `Access denied`（串口被其它工具占用）。

**Q：烧录失败怎么办？**
日志中 `FAILED` / `Access denied` / `failed:` 会以红色显示。确认设备供电稳定、USB 线缆质量、串口未被其它软件占用后，重新点「开始烧录」即可。

**Q：能否同时烧多台？**
可以。多台设备接入后每台显示独立卡片与进度；量产场景可用「保存端子顺序」固定 COM 顺序（写入 `training.json`）。

**Q：任务管理器里为什么有两个 `gb05-forge.exe`？**
一个是主界面进程，另一个是 `--engine-host` 引擎宿主进程（无窗口），用于隔离设备线程与 UI。关闭应用时两者会一起退出；安装包无需额外文件。

**Q：AT 回退没有生效？**
AT 回退依赖设备固件支持 `AT$MYDOWNLOAD=1` / `AT+QDOWNLOAD=1`。发送后需等待设备重新枚举为下载口；若 4 秒后原端口仍存在，界面会恢复为「在线」并记录日志，可检查接线/固件后重试。

**Q：「完成后重启」是否成功怎么判断？**
该选项不走 ABOOT 的 `reboot` / `disconnect`，而是在 `complete` 成功后把
`AT+RESET\r\n` 作为未封装的原始字节写到同一个串口，并保持端口打开最多 3 秒等待设备断开。
日志出现 `sending raw AT command: AT+RESET` 后，只有看到
`AT+RESET completed: device disconnected (reboot observed)` 才表示检测到复位；超时会记录
“未观察到设备断开，无法确认已重启”并把本次烧录标为失败。该实验路径要求写入的新固件在
烧录收尾时已能通过当前串口接收 AT 指令，最终效果仍需在真机上确认。

**Q：旧版固件包或 `fuse` 命令？**
当前实现面向 CRANE 新格式 BTPA 与现有发布包；旧版 `all/part` 分区表转换与 `fuse` 镜像的 `0x20` 字段改写尚未实现，遇到时会记录日志/报错。详见 [`docs/protocol.md`](docs/protocol.md) §8。

**Q：是否已经在真机上验证？**
协议与流程已通过模拟设备/单元/集成测试验证；本开发环境没有 ASR 硬件，首次上机建议先跑一个单分区小包确认时序，再批量使用。

## 开发与验证

```powershell
pnpm build                          # 前端类型检查 + 构建
cd src-tauri
cargo check                         # Rust 后端
cargo test                          # 全部单元/集成/文档测试
```

测试分组与说明见 [`docs/engine-integration.md`](docs/engine-integration.md) §6：

- `tests/package_parse.rs`（34）：ZIP/分区表/命令补全，含真实包 oracle 对比
- `tests/sparse_build.rs`（16）：sparse 不变量、真实镜像、trace 对齐
- `tests/smux_codec.rs`（23）：帧编解码、精确握手序列、MTU 切块、mock 设备
- `tests/flash_session.rs`（1）：内存模拟设备上的完整烧录会话
- `tests/native_engine.rs`（1）：引擎公开 API 与事件生命周期
- `tests/engine_host.rs`（1）：真实 `--engine-host` 子进程 + `engine_client` 往返
- lib 单测（63）与 doctest

`.probe/` 为本地逆向分析/探针目录（已 gitignore），不参与打包；测试夹具在
`src-tauri/tests/fixtures/`，干净 checkout 可直接运行。

## 致谢与声明

- 协议规范、原厂工具与 USB 驱动来自 ASR Micro（翱捷科技）Aboot Tools 2021.04.06 官方发行包，
  USB 驱动版权归原作者所有；`resources/sdk/aboot.h`、`aboot.def` 作为历史参考保留（不参与构建/打包）。
- 本项目的 UI、Tauri 集成、日志与交互为重新设计实现；烧录协议栈（SMUX、fastboot 命令、
  BTPA、sparse、会话/设备管理）为本项目独立实现的 Rust 代码，不加载、不调用厂商 `aboot.dll`。
- 烧录有风险：请使用官方发布包，勿在烧录过程中断电。
