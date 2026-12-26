# Meldow

[English](README.md) · **简体中文**

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset=".github/assets/workspace.svg#still">
    <img src=".github/assets/workspace.svg" alt="一套键盘和鼠标控制两台电脑。指针从 Windows 移到 Mac，再将 Mac 窗口拖到 Windows 扩展屏上。" width="860">
  </picture>
</p>

**Mac 和 Windows 共用一套键盘和鼠标。** 指针移过屏幕边缘，键盘输入也跟着切换。<br>
**Windows 电脑还能当 Mac 的扩展屏。** 把 Mac 窗口拖过去，就能在 Windows 上直接操作。

在同一张画布上排列屏幕，跨设备拖放文件，用一副耳机听多台电脑的声音。

## 下载与安装

在[发布页](https://github.com/musterkill007/meldow/releases/latest)下载最新版本。Meldow 支持搭载 Apple 芯片、运行 macOS 14.2 或更高版本的 Mac，以及运行 Windows 10 22H2（内部版本 19045）或更高版本的 x64 电脑，包括 Windows 11。同一组内的每台电脑请安装同一个版本。

- **Mac。** 下载文件名以 `macos-arm64.zip` 结尾的文件，解压后在访达中把 `Meldow.app` 拖到「应用程序」文件夹。Meldow 使用项目自己的证书签名，未经 Apple 公证，macOS 会拦截第一次启动。先打开一次应用并关掉提示，再打开「系统设置」，进入「隐私与安全性」，在「安全性」一栏点**仍要打开**。
- **Windows。** 下载文件名以 `windows-x64.msi` 结尾的文件并打开。安装包没有发布者签名。在 SmartScreen 窗口中点**更多信息**，再点**仍要运行**。
- **更新。** Meldow 会从 GitHub 检查新版本，有新版本时提示你。只有在你选择后才会下载和安装。

## 组建工作空间

1. **配对设备。** 在局域网内查找附近设备，也可以手动输入 IP 地址。核对设备及其所在组，按提示输入六位配对码，逐台加入信任的电脑。组内设备可以控制本机，连接会验证身份并加密传输。
2. **选择共享内容。** 逐台设置键盘、鼠标和剪贴板共享。在 Mac 上，Meldow 会逐步带你完成键鼠控制、系统音频录制、屏幕录制等授权。请参阅[隐私说明](PRIVACY.zh-CN.md)。
3. **排列屏幕。** 按桌面上的实际位置拖动屏幕，对照边缘连接线检查通道。将指针移过相连的边缘即可切换设备。调整会自动保存到当前布局，可以为不同办公地点分别创建布局。启用紧急暂停快捷键后，长按 Esc 五秒即可暂停整组共享。
4. **传递内容与声音。** 在支持的应用间复制或直接拖放文字、图片和文件。将一台设备设为设备组音频出口，再选择要转发声音的多台设备。音质和麦克风共享可单独设置。

如果同样的几台电脑之间还开着另一个同步剪贴板的工具（例如输入法自带的跨设备复制粘贴），它会把每次复制的内容在另一台电脑上交回给 Meldow。从 0.4.3 起，Meldow 能认出这样回来的文字和图片，不会再发一遍。其他文件（例如录屏）还认不出来，粘贴时可能得到之前的文件。遇到这种情况，请在其中一台电脑上关掉那个功能。

## 将 Mac 桌面扩展到 Windows

- **从 Mac 开启。** 在设备列表中找到在线的 Windows 电脑，选择**开启扩展屏**。
- **从 Windows 发起。** 先在 Mac 上打开这台 Windows 电脑的设备菜单，选择**允许这台设备发起扩展屏并回传键鼠**。再到 Windows 的设备列表中选择**显示「Mac 名称」的扩展桌面**。

把一个或多个 Mac 窗口拖到新建的虚拟显示器上。Meldow 只采集这块屏幕，以 H.264 编码并通过 WebRTC 传到 Windows 查看器。查看器内的键鼠操作会传回 Mac。

- **跟随窗口**按 Windows 画面区域的物理像素调整分辨率。选择**固定 1080p**可保持分辨率不变。全屏时将指针移到底边即可显示工具栏。
- 视频按比例缩放，总像素上限为 3840 × 2160，单边最长 4096 像素。目标帧率随显示器刷新率和分辨率调整，最高 240 fps。实际表现取决于硬件与网络。
- 每台设备同一时间只能参与一个扩展屏会话。关闭某个 Mac 窗口后仍可使用扩展屏。选择**停止扩展屏**结束会话，留在扩展屏上的窗口会尽量移回主屏，位置可能变化。

## 让 AI 操作另一台电脑

组内一台电脑上的 Claude Code 等 AI 程序，可以看到另一台电脑的屏幕，并使用它的鼠标和键盘。Windows 电脑和 Mac 都可以被操作。

1. 在要被操作的电脑上打开设置，进入**键鼠**，打开**允许 AI 操作这台电脑**。锁屏、重启或更新 Meldow 后会自动关闭。Mac 还需要键鼠控制和屏幕录制两项授权。缺少其中一项时，打开开关会带你去系统设置授予。两项也都列在设置的**权限**页里。
2. 在运行 AI 程序的电脑上把 Meldow 添加到 Claude Code，只需一次。其他支持 MCP 的程序同样启动 `meldow-agent mcp`。
   ```sh
   # 在 Mac 上
   claude mcp add --scope user meldow -- /Applications/Meldow.app/Contents/MacOS/meldow-agent mcp
   # 在 Windows 上
   claude mcp add --scope user meldow -- "C:\Program Files\Meldow Workspace\meldow-agent.exe" mcp
   ```
   Meldow 更新后，请新开一个 Claude Code 会话，或用 `/mcp` 重新连接 Meldow。在 Windows 上要先打开 Meldow 再启动 AI 程序，Meldow 每次重新打开后也要重新连接。
3. 直接告诉 Claude 要做什么，例如「在我的 Windows 电脑上打开记事本，写一份购物清单」。

AI 操作一台电脑期间，请不要动这台电脑的键盘和鼠标，也不要用它们去控制别的电脑。指针和键盘只有一套，你的输入会和 AI 的混在一起：你按住的键会改变它的点击，你打的字可能落进它刚点过的输入框。

要让 AI 停下，请在被操作的电脑上关闭开关、暂停共享或锁屏。之后的步骤不再执行。手头这一步可能做完，也可能被打断，所以一段文字可能只输入了一半。停止 AI 程序，或在它所在的电脑上暂停共享，只能阻止新的调用发出。已经发出的那次调用里的步骤仍会执行完，通常需要几秒钟。

开关打开期间，组内其他电脑上的任何程序都能使用它。AI 程序会得到屏幕画面和设备列表，通常还会把它们发送给它的服务商。锁屏界面只能由你操作。Windows 的安全确认窗口在默认设置下（弹出时桌面变暗）也是如此。Mac 在输入文字前会把键盘切换到英文布局，之后不会切回。没有任何英文布局的 Mac 会直接通过当前输入法输入：系统自带的拼音会原样放行，其他输入法未经验证。

## 从源码构建

准备 Node.js 24.14.1、npm 11.11.0、Rust 1.99.0 和 CMake。Mac 使用 Xcode，Windows 使用 MSVC 和 Windows SDK。在仓库根目录构建前端和原生程序，并运行测试。

```sh
npm ci
npm run -w apps/oink build
cargo build --workspace --locked
npm test -w apps/oink
cargo test --workspace --locked
npm run licenses:test
```

签名和安装需单独处理。参阅[持续集成配置](.github/workflows/ci.yml)、[打包入口](build-support/package.py)和 [Mac 虚拟麦克风构建说明](apps/audio-plugin/README.md)。安装虚拟麦克风驱动需要已签名并配置开发团队的应用。

## 来源与许可

Meldow 由 [musterkill007](https://github.com/musterkill007) 开发和维护。问题反馈和功能建议请提交到 [Issues](https://github.com/musterkill007/meldow/issues)。安全问题请按[安全策略](https://github.com/musterkill007/meldow/security/policy)私下报告。

Meldow 是 [Oink](https://github.com/oinkvm/oink)（© 2026 Hachiwii and contributors）的修改版，保留其原始历史。项目基于上游提交 `4101114`，自 2026-11-06 起独立开发。改动包括扩展屏，Meldow 的应用身份、界面、图形和打包配置，以及键鼠路由、剪贴板和文件传输的修复。修改部分 © 2026 musterkill007。

本项目适用 [GPL-3.0-only](LICENSE) 及[附加条款](LICENSE-ADDITIONAL-TERMS.md)。分发二进制文件时须提供完整对应源码，保留原始署名和许可声明，并注明修改内容及日期。不得借上游项目名称宣传衍生产品或暗示其背书。参阅[法律声明](NOTICE)、[第三方许可](THIRD_PARTY_LICENSES.md)和[组件清单](third-party-licenses.json)。
