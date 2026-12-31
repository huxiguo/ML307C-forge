# ASR Aboot 烧录协议（原生实现说明）

> 本文档描述 GB05 Forge 内置的纯 Rust 烧录引擎所实现的协议。协议细节来自对 ASR
> Aboot Tools 2021.04.06 的 `aboot.dll` / `libaboot.so` / `libaboot-tiny.a` 的逆向分析、
> 官方工具运行日志以及自建探针实测；实现代码不加载、不调用任何厂商 DLL。
>
> 对应代码：`src-tauri/src/smux.rs`（SMUX 帧与握手）、`serial.rs`（串口/内存传输）、
> `fastboot.rs`（命令/响应协议）、`session.rs`（命令规划与执行器）、`package.rs` /
> `ptable.rs`（ZIP/分区表）、`sparse.rs`（Android sparse 与切块）、`engine.rs`（设备监听与会话）。

## 0. 分层

```
┌──────────────────────────────────────────────────────────────────┐
│ engine.rs       设备枚举/自动启用/AT 回退/会话线程/事件            │
├──────────────────────────────────────────────────────────────────┤
│ session.rs      download.json 过滤 → require/progress/call/...    │
│                 → complete → reboot/go                           │
├──────────────────────────────────────────────────────────────────┤
│ fastboot.rs     OKAY / FAIL / DATA / INFO / PROG + 20s 超时        │
├──────────────────────────────────────────────────────────────────┤
│ smux.rs         0x7E 帧 / 转义 / HELLO / 读线程 / 握手状态机        │
├──────────────────────────────────────────────────────────────────┤
│ serial.rs       USB CDC-ACM / UART（8N1，115200）；测试用 MemoryPort │
└──────────────────────────────────────────────────────────────────┘
```

设备侧协议分两段：先通过裸串口字节序列建立 SMUX 链路，再在 SMUX 之上跑类
fastboot 文本命令协议；镜像数据经 SMUX `ABOOT_DATA` 帧传输。

## 1. 物理传输与握手

- 串口参数：8 数据位、无校验、1 停止位、无流控；UART 默认 115200，USB CDC 忽略波特率。
- 设备在下载模式下的 USB CDC 端口：ASR VID `0x2ECC`，PID `0x3004` / `0x3017`
  （产品名通常为 `Arom Usb Boot Port` / `ASR Serial Download Device`）。
- 握手为裸字节序列（**不是** SMUX 帧）：

```
Host                          Device
  |-- "UUUU" + 0x7E ----------->|   （约每 100 ms 重发）
  |<-- 0x7E + "UABT" + 0x7E ---|   （设备进入 SMUX 模式）
  |-- "UABT" + 0x7E ----------->|   （确认）
  |<-- 0x7E + "UABT" + 0x7E ---|   （第二次 UABT，可缺省容忍）
  |-- SMUX HELLO(type 1) ----->|   payload = BE16(host MTU=2000)
  |<-- SMUX HELLO_REPLY(type 2)|   payload = BE16(device MTU)
  |=========== RUNNING ========|
```

- 握手阶段同时用“裸 token 解析器”和“SMUX 帧解码器”消费字节，因此设备主动发包
  （`7E UABT 7E` 或连续 `UABT~`）以及对称 HELLO 流程都能工作。
- 超时：厂商握手/链路空闲超时约 6 s；`session.rs` 在握手失败时会按 6 s 超时记录
  `link lost! timeout = 6000ms` 并以 500 ms 间隔重试握手，直到成功或用户停止。
- 运行期链路空闲超过 `link_timeout`（默认 6 s）视为链路丢失；设备日志、响应、心跳
  帧都会刷新空闲计时。心跳（type 5）被忽略但参与空闲计时。

## 2. SMUX 帧格式

| 字段 | 说明 |
|---|---|
| 分隔符 | `0x7E`（帧首、帧尾） |
| 转义符 | `0x7D`；payload 中 `0x7E` → `7D 5E`，`0x7D` → `7D 5D` |
| 类型标记 | 仅非 0 类型：`0x7D` + `(type ^ 0x20)`（即 type 1..5 → `21..25`） |
| 空帧 | 连续/空 `0x7E` 被忽略，不产生帧 |

| type | 名称 | 方向 | 语义 |
|---|---|---|---|
| 0 | `RAW` / `STDIO` | 双向 | 设备异步日志文本（如 `[INFO: Preboot   ] ...`）；握手阶段可携带 `UABT` |
| 1 | `HELLO` | 双向 | payload BE16 MTU |
| 2 | `HELLO_REPLY` | 双向 | payload BE16 MTU |
| 3 | `ABOOT_CMD` | 双向 | ASCII 命令行（主机→设备）/ 响应行（设备→主机） |
| 4 | `ABOOT_DATA` | 双向 | 镜像数据块；主机发送时按设备 MTU 分帧 |
| 5 | `HEART_BEAT` | 设备→主机 | 忽略（不计入 fastboot 队列） |

主机侧发送：

- 命令：每条命令一个 type 3 帧（命令长度必须 ≤ 协商 MTU）。
- 数据：fastboot 层保持厂商的 1024 字节提交粒度；SMUX 层按协商 MTU 切帧
  （MTU ≥ 1024 时每块一个 1024 字节帧；更小 MTU 会继续切分）。每块只做普通串口写，
  不等待物理线缆排空；每块之间非阻塞消费设备 `PROG`/`INFO`，整个
  `download:<size>` 结束后只 flush 一次。
- 上层读取到的 type 0 → 日志（`#=> <text>`），type 3 → 响应行，type 4 → 上传数据。

## 3. 类 Fastboot 命令协议

设备响应是一行文本 = 4 字节状态前缀 + payload（无分隔符）：

| 响应 | 处理 |
|---|---|
| `OKAY<payload>` | 成功；`getvar` 等返回 payload |
| `FAIL<reason>` | 失败；空 reason → `remote failure`，否则 `remote: <reason>` |
| `DATA<hex size>` | 仅当等待下载数据时合法；解析 16 进制长度并校验 ≤ 请求大小 |
| `INFO<text>` | 异步信息，记录 `(flasher) <text>`，继续等待 |
| `PROG<number>` | 进度 0..100（十进制或 `0x` 十六进制）；转换为累计权重后上报，继续等待 |
| 其他 | `unknown status code` |

命令列表：

| 命令 | 说明 |
|---|---|
| `getvar:<name>` | 读取变量，返回 `OKAY<payload>`；用于 `product`/`version`/`max-download-size`/`partition-type:<part>` 等 |
| `progress:<8 hex>` | 设置设备侧进度总量（`%08x`，小写）；设备之后用 `PROG` 百分比汇报 |
| `download:<8 hex size>` | 请求发送 size 字节；设备回 `DATA<hex size>`（或 `OKAY`）；随后主机按协商 MTU 封装为 `ABOOT_DATA` 帧发送原始字节，设备回 `OKAY` 结束 |
| `verify` | 校验已下载镜像 |
| `call` / `nop` | 执行已下载 preboot/flasher；旧 BootROM 用 `call`，新 AROM-TINY-BOOT2（≥2021.01.17）用 `nop` |
| `partition` | 将已下载的分区表写入设备 |
| `erase:<partition>` | 擦除分区 |
| `flash:<partition>` | 将已下载的 sparse 块写入分区（设备保留跨块已写数据） |
| `complete` | 等待后台擦除/写入完成；可能耗时数秒 |
| `disconnect` | 原厂 flasher 支持的延迟复位命令；当前“完成后重启”实验路径不发送它，见 §4.10 |
| `go` | 启动新写入的系统（显式选择“启动系统”时使用） |
| `fuse` | 熔丝编程（下载后执行；见 §8 限制） |

超时：普通命令 20 s（厂商 9 s 左右）；`complete` 180 s；最终 `AT+RESET` 等待端口断开最多 3 s，
`go` 最多等待 3 s。

镜像发送以 64 KiB 为一组提交给 SMUX；SMUX 仍按协商 MTU（原厂 flasher 通常为 1024）切成相同的
`ABOOT_DATA` 帧，再把多帧合并为约 64 KiB（以完整帧为边界）的系统/USB 写入。这样不改变线上协议，同时避免每
1 KiB 调用一次串口写入造成吞吐量下降。

## 4. 命令规划与执行顺序

### 4.1 命令过滤与进度权重（`session::build_plan`）

输入 `download.json` 的命令数组与启动选项：

1. 禁用组 = `disabledGroups` ∪（非生产模式下）所有包含 `productionOnly:true` 命令的组。
2. 跳过禁用组；对**被跳过的** `flash`/`erase`/`fuse` 命令累加 `weight` 得到 `disabled_weight`。
3. 保留的 `progress` 命令：`value = 原 value - disabled_weight`（饱和减法）；该值即总进度权重；
   若没有 `progress` 命令则回退为保留的 `flash`/`erase`/`fuse` 权重之和。
4. 命令表末尾追加调度标记 `reboot`（`options.reboot`）与 `go`（`options.autoBoot`）。其中
   `reboot` 不会作为普通 fastboot 文本命令或 ABOOT_CMD 发给设备，只表示 `complete` 后执行
   原始 `AT+RESET` 重启实验流程。
5. 进度事件 `progress` 为“累计权重”：设备 `PROG n` → `total_weight * n / 100`；每完成一个
   `flash`/`erase` 命令也会推进到对应累计权重，最终保证到达 `total_weight`。

### 4.2 隐式 BootROM 信息

执行命令列表前，引擎发送（不记录 OKAY）：

```
getvar:version-bootrom
getvar:version-boot2
getvar:platform
```

日志：`processing command [get bootrom info]`。`version-boot2 == "AROM-TINY-BOOT2"` 时：

- `require product` 的期望值强制为 `arom|arom-tiny`；
- 若 `version-bootrom >= "2021.01.17"`，`call` 的最终执行命令改用 `nop`。

### 4.3 `require` / `reject`

- 日志：`processing command [require <name> <value>]`、`Checking <name>`。
- `name == "board"` 时实际查询 `product`。
- 值按 `|` 分割；以 `*` 结尾表示前缀匹配，否则精确匹配（对比前 trim）。
- `require` 要求命中，`reject` 要求不命中。
- 成功：`OKAY [  x.xxx s]`；失败：`FAILED`、`Device <path> is '<actual>'.`、`Update requires/rejects '<value>'`，并中止。

### 4.4 `progress`

- 日志：`processing command [progress <name> <value>]`、`setting total progress`。
- 发送 `progress:<value 8 hex>` → `OKAY`。

### 4.5 `call <image>` / `boot <image>`

1. 日志 `processing command [call <image>]`。
2. `getvar:max-download-size` → 日志 `target reported max download size of N bytes`
   （支持十进制、`0x` 十六进制以及裸十六进制）。
3. 从 ZIP 读取镜像；日志 `extracting <image> (<Bytes|KB|MB>)...`（按 <1024 / <1 MiB / 更大）。
4. 日志 `Sending '<image>' (<size>>10> KB)`；`download:<len>` + 数据 → `OKAY`。
5. 日志 `verifying`；`verify` → `OKAY`。
6. 日志 `calling`（新 BootROM 为 `noping`）；`call`（或 `nop`）→ `OKAY`。

### 4.6 `partition <image>`

1. 同上的 max-download-size、读取镜像、`Sending ...` + 下载。
2. 若镜像是 BTPA 分区表：把 `cust` 类型改写为 `raw`，并重算尾部 CRC32（见 §6）。
3. 日志 `setting partition`；发送 `partition` → `OKAY`。

### 4.7 `flash <partition> <image>`

1. 日志 `processing command [flash <partition> <image>]`；查询 max-download-size；读取镜像并日志 `extracting ...`。
2. 将镜像转为 Android sparse 并按 `max-download-size` 切块（§7；`sparse::build_sparse_chunks`）。
3. 查询 `getvar:partition-type:<partition>`；若为 `ubi` 或 `ext4`（忽略大小写）：
   日志 `Erasing '<partition>'...` → `erase:<partition>` → `OKAY`。
4. 对每个 chunk（共 N 个，从 1 开始）：
   - 日志 `Sending sparse '<partition>' i/N (<chunk.len()>>10> KB)...`
   - `download:<chunk.len()>` + 原始 chunk 字节 → `OKAY`
   - 日志 `Writing '<partition>' i/N...`
   - `flash:<partition>` → `OKAY`
5. 每个 chunk 完成后按比例推进进度权重；全部完成后推进整个命令权重。

> 每个 chunk 都是完整独立的 sparse 文件（`total_blks` 覆盖整张对齐镜像，其余块用
> DONT_CARE 表示），**不要**拼接或再次转换；顺序下发即可，设备保留前面 chunk 已写块。

### 4.8 `erase <partition>`

日志 `processing command [erase <partition>]`、`Erasing '<partition>'...`，发送 `erase:<partition>` → `OKAY`。

### 4.9 `fuse <image>`

近似实现：查询 max-download-size、读取并下载镜像（日志 `Downloading '<image>'`），
日志 `programming fuse blocks`，发送 `fuse` → `OKAY`。注：厂商会在下载前改写镜像
偏移 `0x20` 处的一段字段；当前未实现该改写（测试包不含 `fuse`，见 §8）。

### 4.10 收尾

1. 日志 `waiting for all operations to complete`；发送 `complete` → `OKAY`
   （允许较长等待，超时 180 s）。
2. 若选择“完成后重启”：日志 `Rebooting...`、`sending raw AT command: AT+RESET`，随后绕过
   SMUX / `ABOOT_CMD` 封包，直接把 `AT+RESET\r\n` 写到当前已打开的串口，并保持该端口打开最多
   3 s。真实重启会令 USB CDC 端口消失，因此只有读到 `LinkEvent::Closed`（端口断开）才输出
   `AT+RESET completed: device disconnected (reboot observed)` 并算成功。3 s 内仍保持连接则报
   “未观察到设备断开，无法确认已重启”，设备状态为 `FAILED`；不会仅凭字节已写入而误报成功。

   这是针对当前固件收尾行为的实验路径，不是原厂 `libaboot` 的重启实现：原厂工具的选择器只把
   `options.reboot` 交给引擎，官方文档描述为烧录完成后板卡自动重启。GB05 改为直接验证
   `AT+RESET` 能否经同一个 COM 口生效。因此成功前提是新写入的固件在 `complete` 后已由 AT
   解释器处理该串口；若新固件仍停留在 flasher / ABOOT 模式，超时报错会明确暴露这一点，需要在
   真机上决定是否先用 `go` 启动系统或恢复其他复位时序。实现不发送 `disconnect`，也不把 ABOOT
   `reboot → OKAY` 当作真实复位。
3. 若显式选择“启动系统”：`Booting...` → `go`。收到 `OKAY` 或观察到设备断开才算成功；静默
   超时会报告“未确认启动”。
4. 日志 `all finished. total time: x.xxx s`；设备状态置为 `SUCCEEDED`，进度补到总权重。
5. 任意命令失败：日志 `failed: <reason>`，设备状态 `FAILED`；用户停止则静默退出。

## 5. 固件包格式

ZIP 根目录：

- `download.json`：命令数组（可为对象/数组字段；本实现按引擎规则补全）。
- `partition.bin`：BTPA 分区表（固定条目名查找）。
- 镜像文件：由命令的 `image` 字段指定；支持带目录的路径。

### 5.1 命令补全规则（`package.rs`，与厂商实测一致）

1. 每个命令对象都确保存在 `image` 键（缺失补 `null`）。
2. `image` 为非空标量（字符串/数字/布尔）时，查找键 = 若 `version-bootrom` 非空/非 null
   则为 `<version-bootrom>/<image>`，否则 `<image>`；**无根目录回退**。找到后写入
   `imageSize` = ZIP 条目未压缩大小；若原来没有 `version-bootrom` 键则补 `null`。
3. `image` 为 `null`/空串：不补 `imageSize`/`version-bootrom`。
4. 其余字段、未知命令、字段顺序保持不变；权重不重算。
5. 缺失镜像 → 返回明确错误（含查找键与命令位置）；厂商行为是记录日志并继续但输出空
   命令表，本实现选择显式失败。

### 5.2 BTPA 分区表（`ptable.rs`）

固定 2188 字节布局（小端）：

| 偏移 | 大小 | 字段 |
|---|---|---|
| 0 | 4 | magic `0x41505442`（`"BTPA"`，字节 `B T P A`） |
| 4 | 4 | count（1..=32） |
| 8 | 32×68 | 条目数组 |
| 2188−4 | 4 | CRC32（覆盖前 2188−4 字节） |

条目 68 字节：`name[32]`、`type[16]`、`start u32`、`size u32`、`vstart u32`、`vsize u32`、
`depth u32`（按引擎输出字段顺序序列化为 `depth,name,type,start,size,vstart,vsize`）。

- `package`/`ptable` API 默认在完整 2188 字节表上校验 CRC；但**引擎在 CRC 不匹配时
  记录警告并回退到与厂商一致的宽松解析**（厂商完全忽略 CRC），避免拒绝官方工具能
  正常使用的包。短表（`count < 32` 且长度不足）不校验。
- `type` 可为 `group`/`flash`/`part`/`raw`/`ubi`/`ext4` 等；`cust` 在 `partition` 下发前改写为 `raw`。

## 6. Android Sparse 与 Resparse（`sparse.rs`）

镜像在 `flash` 前总是转换为 sparse 并按设备 `max-download-size` 切块：

- 块大小 4096 字节；厂商文件头 32 字节：magic `0xED26FF3A`、major 1、minor 0、
  file_hdr_sz 32、chunk_hdr_sz 16、blk_sz 4096、total_blks、total_chunks（含 CRC 尾块）、
  image_checksum 0，随后 4 字节零填充。
- 块编码：完整 4096 块内 1024 个 LE u32 全相同 → FILL（`0xCAC2`，4 字节值），
  否则 RAW（`0xCAC1`，原始字节）；末尾残块 RAW 并补零到 4096。相邻同值 FILL / 相邻
  RAW 合并。全零块编码为 FILL(0)，不编码为 DONT_CARE。
- 厂商 chunk 头 16 字节（标准 12 字节字段 + 4 字节零填充）。RAW 体为 payload 并补零；
  DONT_CARE 总长 16；FILL 总长 24（16 字节头 + 4 字节值 + 4 字节尾填充）。
- 每个输出 chunk 是独立 sparse 文件：32 字节头 + 前导 DONT_CARE（非首块）+ 拥有的
  RAW/FILL 块 + 末尾 DONT_CARE（补到 `total_blks`）+ `0xCAC4` CRC32 尾块（20 字节）。
  `total_blks = ceil(len/4096)`；CRC 覆盖该 chunk 实际拥有的 RAW/FILL 逻辑块。
- Resparse：`max_len = min(max_download_size, 1 GiB)`；预算沿用厂商 `max_len - 56`，
  按厂商实际 RAW/FILL 长度计数并应用 1/8 规则；若扩展头使边缘 chunk 恰超上限，则退回
  最后一个块重新序列化，保证最终长度不越界。
- 最小 `max-download-size`：≤ `0x1067`（4199）报错（与厂商文案一致）。

测试：`src-tauri/tests/sparse_build.rs`（16 个用例，含真实镜像与旧包 trace 对齐）。

## 7. 设备生命周期与事件

事件回调 JSON（`engine.rs` 通过 `events.rs` 发送，`lib.rs::map_event` 转前端）：

| event | 名称 | 负载 |
|---|---|---|
| 0 | SYSTEM_LOG | `{event, locationInfo, message}`（message 末尾带 `\n`） |
| 2 | DOWNLOAD_START | `{event:2}` |
| 3 | DOWNLOAD_STOP | `{event:3}` |
| 4 | DOWNLOAD_GET_TRAININGS | `{event:4, trainings:[{locationInfo, order}]}` |
| 5 | DEVICE_NEW | `{event:5, path, order, status, enabled, progress, locationInfo, triggered, vendorId, productId, displayName, description}` |
| 6 | DEVICE_CHANGE | 同 event 5 字段，`event:6` |

- 引擎不使用/不发送 event 1（DOWNLOAD_INIT），前端 `open_package` 直接取响应数据。
- 设备 `status`：`ONLINE` → `CONNECTING` → `RUNNING` → `SUCCEEDED` / `FAILED` / `OFFLINE`。
- `locationInfo`：USB 物理位置（如 `Port_#0003.Hub_#0006`）或 USB 序列号/COM 名，
  作为 UI 合并设备事件的稳定 id；`get_trainings` 用它保存端口顺序。
- 设备发现：每 300 ms 枚举串口，但枚举结果只作为候选。ASR USB BootROM 描述符直接准入；
  ASR 运行模式口仅在开启 AT 回退时准入；普通 COM/CH340/UART 仅在 `usbOnly=false` 时
  执行真实 SMUX 握手，成功后才发 `DEVICE_NEW`（`order=0`）。无关串口不会创建设备条目。
  已准入设备移除时发 `OFFLINE`。
- 自动启用（`usbAutoEnable`）：
  - `usbOnly=true`：仅自动启用通过 USB 身份识别的 ASR BootROM 口；若开启 `atFallback`，
    也自动触发已识别的 ASR AT 回退口。无关 USB 串口不会进入设备列表。
  - `usbOnly=false`：未知 UART/USB 串口先进行 SMUX 握手探测，只有协议匹配的端口才会
    准入并自动启用；AT 口仍需 `atFallback`。
  - `enableOnce=true`：同一次运行中相同 `locationInfo` 只自动启用一次。
- 手动启用：`enable_device(path)`；`usbOnly=true` 时拒绝非 USB 端口；AT 口未开 `atFallback` 时给出指引错误。
- 启用顺序：按启用先后分配 `order = 1,2,...`（`DEVICE_NEW` 时为 0）。
- AT 回退：对 ASR 运行模式串口（VID `0x2ECC`/`0x2C7C`/`0x1E0E` 且非 BootROM）依次发送
  `AT$MYDOWNLOAD=1\r\n`、`AT+QDOWNLOAD=1\r\n`，等待设备重新枚举为 BootROM 口（自动启用由监听线程完成）；
  若 4 s 后原端口仍存在，恢复 `ONLINE` 允许重试。
- 停止：置停止标志 → 结束监听/会话 → 记录 `stopping...`、`device offlined`、`extinguishing...`、
  `disconnecting...` → 发 event 3 → 设备 `OFFLINE` 事件 → `received all devices closed message.`、
  `aboot download engine stopped successfully.`。
- 启动日志序列与厂商一致：`starting aboot download engine...`、`extracting download.json...`、
  `download engine running in upgrade mode!` / `production mode!`、event 2、
  `aboot download engine started successfully.`、`getting serial devices list...`。

## 8. 与厂商实现的差异、限制与验证状态

已知差异（多为更安全/更明确的行为）：

1. `partition.bin` CRC：`package::open_package` 默认校验；引擎在 CRC 不匹配时记录警告
   并回退宽松解析（与厂商一致）；直接调用包 API 的代码可用 `parse_lenient` /
   `verify_ptable_crc:false` 获得完全一致的宽松行为。
2. 缺失镜像：本实现报错；厂商输出空命令表继续（参考 UI 会异常）。
3. 非数组 `download.json` / 对象型 `image`：厂商可能静默挂起；本实现给出明确错误。
4. `fuse` 镜像偏移 `0x20` 的改写未实现（现有测试包不含 `fuse`）。
5. 旧版 BTPA 布局（`all`/`part` 前置表）转换未实现；当前 CRANE 包为新型布局。
6. `dumpEnable`、`enableOnce` 的极少数边界语义按主流程近似；`upload` 命令不支持。
7. 握手失败重试策略、超时值（20 s / 180 s）比厂商更宽松；链路空闲 6 s 仍按厂商语义。

验证状态：

- 已通过：协议核心单测、包解析与 oracle 逐字段对比（30 命令/27 分区）、sparse 16 项
  不变量与 trace 对齐、SMUX 23 项（含精确握手字节序列、MTU 切块、mock 设备）、
  端到端 `flash_session`（模拟设备全流程：require/progress/call/partition/flash/erase/complete，
  并验证完整 `AT+RESET\r\n` 原始写入及由端口断开确认重启）、
  原生引擎与宿主进程集成测试、前端 `vue-tsc` + Vite 构建。
- **未在真实硬件上验证**：本开发机无 ASR 设备；真实设备的时序、AT 回退、多设备并行、
  `AT+RESET` 收尾复位、`fuse`/旧包兼容等需在硬件上最终确认。首次上机建议先用开发模式 +
  单分区包验证。
