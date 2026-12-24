# Meldow Windows 验收

**执行状态为未执行。** Windows 构建、安装、系统授权、Mac 与 Windows 双机和多机操作均需分别记录。只读预检不会安装软件、启动 Meldow、调整权限、写入注册表或改动已有配对。

## 先核对交付文件

使用 Windows 10 22H2（内部版本 19045）或更新的 Windows x64。用独立可信渠道提供的 SHA-256 核对验收脚本和源码压缩包。保留压缩包原名，把完整源码解压到新的本地短路径。脚本目录与解压目录平级，保持源码原有字节和换行。目录示例如下。

```text
D:\MeldowLab\
  windows-acceptance\
    Invoke-MeldowAcceptance.ps1
    build_windows.py
    README.zh-CN.md
  Meldow-版本号-source-提交前12位.tar.gz
  Meldow-版本号-source-提交前12位\
    source-inventory.json
    source\
      build-support\package.py
      packaging\identity.json
      Cargo.lock
      package-lock.json
```

在普通权限的 64 位 PowerShell 中运行。下列命令通过输入提示取得交付时记录的值。压缩包摘要对应整个文件，源码树摘要对应解压后的产品文件、路径和权限标记。

```powershell
Set-Location -LiteralPath 'D:\MeldowLab\windows-acceptance'
$archive = Read-Host 'Absolute path of the original .tar.gz'
$archiveHash = Read-Host 'Trusted archive SHA-256'
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $archiveHash) { throw 'Archive mismatch' }
$inputs = @{
  BundleRoot = Read-Host 'Absolute folder containing source and source-inventory.json'
  SourceCommit = Read-Host 'Full 40-character source commit'
  SourceTreeSha256 = Read-Host 'Trusted source tree SHA-256'
  ArchivePath = $archive
  ArchiveSha256 = $archiveHash
}
.\Invoke-MeldowAcceptance.ps1 @inputs
```

默认只读预检可从本地硬盘或移动盘读取源码，包括 exFAT 和 FAT32。结果仅在控制台输出 JSON。检查 `source.verified`、`system.supported` 和 `system.webview_available`。预检逐文件校验长度、内容和整棵源码树，拒绝多余文件、缺项、符号链接和目录联接。未提供原始压缩包时可同时省略 `ArchivePath` 与 `ArchiveSha256`，对应项保持 `not_checked`。摘要能核对文件一致性，发布者身份仍需可信签名确认。

`installed_versions` 仅读取固定位置的版本号，空值表示未在该位置检出版本。机器级 WebView2 是安装运行前提。`missing_build_tools` 显示当前终端没有识别到的构建工具。脚本执行受系统策略限制时，使用组织批准的签名脚本或受控构建环境。

## 单独生成本地 MSI

使用普通权限的 x64 Developer PowerShell，确保 MSVC x64 和 Windows SDK 的 `cl.exe`、`link.exe`、`dumpbin.exe`、`rc.exe` 在 PATH 中。准备 Rust 1.99.0 的 x86_64-pc-windows-msvc 工具链、cargo-about 0.9.2、Node.js 24.14.1、npm 11.11.0、64 位 Python 3.11 以上（项目 CI 使用 3.14.6）、CMake、.NET 运行时、Windows PowerShell 与系统 tar。预检检查工具路径，正式构建检查版本。入口不安装缺失的工具。

确认允许构建机下载依赖后再执行下一步。构建需要访问 npm、crates.io、NuGet 与 VB-Audio，原打包脚本会校验固定依赖并把驱动压缩包作为资源装入 MSI。构建阶段使用单独的源码副本、编译缓存和临时目录，不安装驱动，不使用已有签名密钥，不上传符号。

在设置好 `$inputs` 的同一终端运行。**构建输出须位于本地 NTFS 卷。** 安装包测试需要创建目录联接和硬链接。其他文件系统会在创建输出目录前被拒绝，移动盘上的源码可保留原位。每次选择一个从未使用的输出目录，父目录须已存在且可写。输出目录与用户资料、系统目录、源码、验收脚本分开。内部构建号使用与本轮 Mac 构建约定的一致值。

```powershell
$run = Read-Host 'New absolute output path, for example D:\MeldowLab\run-001'
$number = [int](Read-Host 'In-house build number')
.\Invoke-MeldowAcceptance.ps1 @inputs -Build -OutputRoot $run -BuildNumber $number
Get-Content -LiteralPath (Join-Path $run 'report.json') -Raw
```

入口先运行项目的 Windows 安装包、权限契约、文件清单和驱动资源检查，再调用 `build-support/package.py --platform windows`。平台脚本编译、反编译并核验 MSI。完成后，`report.json` 记录构建号、源码摘要、工具版本、检查项和 MSI 文件相对路径、大小、SHA-256。失败时查看 `stage` 和终端报错，在全新输出目录重试。输出目录创建前失败只在终端报告。

**`built_unsigned` 表示未签名的本地构建。** 保持 `authenticode=not_verified` 和 `physical_acceptance=not_run`。签名后需对最终文件重新计算摘要，单独核验发布者、时间戳与内嵌可执行文件签名。安装、系统权限变更、替换正在使用的应用、对外发布都需另行确认。保留报告，按保密要求管理源码副本和私有符号目录。

## 真机验收记录

记录 Mac 与 Windows 的版本和构建号、OS 版本、显示器数量、缩放、分辨率、刷新率、测试时间和每项实际表现。只使用专用测试资料。结果可填通过、失败、阻塞或未执行，附可复现步骤和已脱敏证据。保留已有应用、授权记录与配对数据。

| 验收项 | 实机操作与通过标准 | 结果 |
| --- | --- | --- |
| 安装身份 | 获准安装后核对 Meldow Workspace 快捷方式、MeldowInput 服务和版本。上游原版应用、旧 Meldow 的安装与资料保持可回退 | 未执行 |
| 首次授权 | 用新身份重新配对。由用户确认需要的 Mac 辅助功能、系统音频录制、录屏等系统授权，返回应用后状态与功能一致 | 未执行 |
| 发现与配对 | 自动发现与手动地址各验证一次，核对配对码。断开再连接后保留设备组 | 未执行 |
| 键鼠与光标 | 分别从 Mac、Windows 发起，单端打开已配对设备的键鼠共享。连续往返穿屏，源端光标消失，目标端只显示一个光标，收回后无残留按键或拖动 | 未执行 |
| 统一画布 | 拖动各台设备，检查两端真实屏幕上的边缘连接线。保存、切换方案并撤销重做，位置和穿屏方向一致 | 未执行 |
| 单屏定位 | Mac 开启到 Windows 的扩展屏。关闭常规系统排列同步时仅拖动会话虚拟屏，其他屏和电脑原位不变。核对系统显示设置、真实指针落点及撤销重做 | 未执行 |
| 接收端定位 | 在绑定的 Windows 查看端移动该虚拟屏，实际 Mac 显示器排列同步。第三台电脑和无关虚拟屏没有会话权限。占用位置应被拒绝且保留原位 | 未执行 |
| 两端发起 | 在 Mac 授权指定设备后，Windows 可发起查看 Mac 扩展桌面的请求。撤回授权后重新请求被拒绝 | 未执行 |
| 分辨率与刷新率 | 在查看器切换跟随窗口、固定 1080p、全屏及不同 DPI/刷新率的屏幕，记录实际输出与可用帧率，检查清晰度、比例与点击落点 | 未执行 |
| 断开与回收 | 停止扩展、断网、暂停、休眠唤醒分别验证。虚拟屏和预览消失，窗口回收、输入释放。重连后旧会话的撤销请求不得移动新屏 | 未执行 |
| 音频、剪贴板和文件 | 经授权后选择音频出口、测试多源音频和音量；双向复制文字、图片、文件并验证原生跨设备拖放及取消 | 未执行 |
| 三到四台电脑 | 一套键鼠连续穿过各设备，验证音频汇聚、剪贴板、文件传递、离线成员、合组、布局方案及多屏重连 | 未执行 |
| 暂停恢复 | 已启用紧急暂停快捷键时长按 Esc 五秒，确认整组暂停。恢复后逐项验证输入和音频，无残余光标、按键或未授权的扩展屏 | 未执行 |
| 升级回退 | 仅在另行批准的隔离设备验证升级与卸载，核验其他产品未被中断或清理。记录回退后旧版应用和数据的实际可用状态 | 未执行 |
