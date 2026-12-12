# oink-v

基于 [Oink](https://github.com/oinkvm/oink) 维护的修改版，新增在 Windows 上显示的 Mac 扩展屏。

Mac 针对已配对在线的 Windows 设备开启一块空的扩展屏（虚拟显示器），像使用普通显示器一样把任意多个 Mac 窗口拖入或拖出。只采集这块屏，用硬件 H.264 编码（按 Windows 查看器所在显示器的刷新率、画面分辨率和负载自动调节，最高 240 fps，旧版查看器默认 60 fps），经 WebRTC 显示在 Windows 的一个 Oink Viewer 窗口中，可跟随窗口、固定 1080p 或全屏；Viewer 上的键鼠经 Oink 回到 Mac。关闭某个窗口不会结束会话，停止扩展屏才结束，届时仍在扩展屏上的窗口会尽量移回主屏（不保证回到原位置）。每台设备一个会话。两端都需要本仓库构建的版本：只支持早期窗口共享的对端会提示更新，本仓库的 Windows 版本仍可显示早期 Mac 版本共享的单个窗口。扩展屏的双机验收进行中。

选择「跟随窗口」时，扩展屏按 Windows 画面区域的物理像素调整。全屏时将鼠标移到屏幕底边即可显示工具栏，移开后自动隐藏。两端都更新后，横屏、竖屏和超宽屏共用 3840×2160 的总像素预算，每边最长 4096 像素。超出范围时等比缩小，视频宽高取偶数。较早的扩展屏接收端仍使用最大宽 3840、高 2160 的限制。

本仓库独立维护修改内容，保留原 Oink 项目的署名、提交历史、许可证及第三方声明。以下为上游项目说明。

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/banner-zh-CN-dark.png">
    <img alt="Oink — Oink Is Not only a KVM。你的电脑，合而为一" src=".github/assets/banner-zh-CN-light.png" width="860">
  </picture>
</p>

## 上游 Oink — Oink Is Not only a KVM

[English](README.md) | **简体中文** | [日本語](README.ja.md) | [한국어](README.ko.md)

Oink 是 Oink Is Not only a KVM 的缩写，是一款在多台 Windows 和 Mac 设备间建立对等共享网络的现代软件。同时使用任何设备的键盘、鼠标、触摸板操控任意邻近设备，保持统一、原生的操作手感；将多台设备的音频通过连接至一台设备的扬声器或耳机播放；支持剪贴板共享和跨设备拖拽；支持局域网设备自动发现；默认加密传输。

## 安装

从 [GitHub Releases](https://github.com/oinkvm/oink/releases) 下载安装包和对应的源码。

支持的操作系统和版本：

- **Mac**：仅支持 Apple 芯片（arm64），macOS 14.2 及以上
- **Windows**：x64，Windows 10 22H2（build 19045）及以上，或 Windows 11

如果 SmartScreen 提示“Windows 已保护你的电脑”，仅在出现相应选项时点击 **更多信息 → 仍要运行**。UAC 可能显示发布者未知。

### 赞助

如果这个项目帮助到了你，可以考虑赞助我一些 AI 订阅费用。这些 Token 会让 Oink 发展得更好。

<a href="https://ko-fi.com/hachiwii"><img alt="Ko-fi" src="https://ko-fi.com/img/githubbutton_sm.svg" height="36"></a>

## 贡献

本项目不接受没有上下文的 PR，因为没有人能对代码进行 Review。欢迎通过 [Issues](https://github.com/oinkvm/oink/issues) 提交一切问题反馈和功能请求，在反馈问题时，最好能带上你的设备环境、诊断数据、复现流程和 AI 排查结论。在真实环境中使用和反馈是对该项目的最大贡献。

## 常见问题

**Oink 是基于 Deskflow 或兼容 Deskflow 的吗？**\
不是。Oink 是完全从零开始的项目，使用自研的对等（非客户端-服务端）协议，不兼容其他软件 KVM。

**必须指定一台设备为控制端吗？**\
不必须。Oink 采用对等网络设计，连接在任何设备上的键鼠都可以用来控制其他设备。

**支持共享触摸板手势吗？**\
支持，但 Windows 触摸板未经过测试。

**支持跨操作系统的剪贴板共享和跨设备拖拽吗？**\
支持。剪贴板会在设备间自动同步，也可以直接将文字、图片、文件从一台设备拖拽到另一台设备，甚至直接拖进 Chrome 等应用内。

**个人或商业使用 Oink 需要购买许可吗？**\
不需要。Oink 是以 GPL-3.0-only（附带附加条款）发布的自由软件，可以用于任何个人或商业用途，无需申请额外许可。如果分发 Oink 或基于它修改的版本，必须以同一许可证提供完整源码，保留原作者署名和许可声明，并标明所做的修改；按附加条款，也不得以 Oink 的名义推广衍生产品。仅供自己使用的修改、不对外分发时，没有这些义务。

## 许可证

本项目以 [GPL-3.0-only](LICENSE) 许可证发布，并附有[附加条款](LICENSE-ADDITIONAL-TERMS.md)。
