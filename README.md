# oink-v

A modified version of [Oink](https://github.com/oinkvm/oink), maintained in this repository with a Mac extended display shown on Windows.

From a paired, online Windows device, the Mac opens an empty extended display (a virtual monitor). Drag any number of Mac windows onto it or back as with any monitor; it is captured alone, encoded with hardware H.264 at a rate matched to the Windows viewer’s monitor (up to 240 fps depending on resolution and load, 60 fps with older viewers), sent over WebRTC and shown in one Oink viewer window on Windows, which can follow its own size, keep a fixed 1080p stream, or go full screen. Input over the viewer is routed back to the Mac through Oink. Closing a window does not end the session; stopping the extended display does, and windows still on it move back to the main display (best effort, not their exact earlier positions). One session per device. Both devices need builds from this repository: a peer with only the earlier window-sharing release is told to update, and a Windows build from this repository still shows a single window shared by an earlier Mac build. Two-device acceptance of the extended display is in progress.

Follow Window uses the physical pixels of the Windows picture area. In full screen, move the pointer to the bottom edge to reveal the toolbar. With both devices updated, landscape, portrait and ultrawide displays share a 3840×2160 pixel budget with a maximum of 4096 pixels per side. Larger pictures scale down proportionally, with even dimensions for video. Earlier extended-display viewers keep their 3840 by 2160 width and height limits.

This is an independently modified version. Original Oink attribution, commit history, licensing, and third-party notices are retained. The documentation below describes the upstream project.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/banner-dark.png">
    <img alt="Oink — Oink Is Not only a KVM. Your computers, working as one." src=".github/assets/banner-light.png" width="860">
  </picture>
</p>

## Upstream Oink — Oink Is Not only a KVM

**English** | [简体中文](README.zh-CN.md) | [日本語](README.ja.md) | [한국어](README.ko.md)

Oink, short for "Oink Is Not only a KVM", is modern software that builds a peer-to-peer sharing network across multiple Windows and Mac computers. Use the keyboard, mouse and trackpad of any device to control any nearby device, with the same native feel everywhere; play the audio of several devices through the speakers or headphones connected to one of them; share the clipboard and drag and drop between devices; discover devices on the local network automatically; all traffic is encrypted by default.

## Install

Get installers and matching source from [GitHub Releases](https://github.com/oinkvm/oink/releases).

Supported operating systems and versions:

- **Mac:** Apple silicon (arm64) only, macOS 14.2+
- **Windows:** x64, Windows 10 22H2 (build 19045)+ or Windows 11

If SmartScreen says "Windows protected your PC", use **More info → Run anyway** only if offered. UAC may show an unknown publisher.

### Sponsor

If this project helps you, consider sponsoring some of my AI subscription costs. Those tokens help make Oink better.

<a href="https://ko-fi.com/hachiwii"><img alt="Ko-fi" src="https://ko-fi.com/img/githubbutton_sm.svg" height="36"></a>

## Contributing

This project does not accept pull requests without context, because there is no one to review the code. Please use [Issues](https://github.com/oinkvm/oink/issues) for all bug reports and feature requests. When you report a problem, please include your device environment, diagnostic data, steps to reproduce and your AI-assisted investigation's conclusions. Using Oink in real environments and sending feedback is the biggest contribution to this project.

## FAQ

**Is Oink based on, or compatible with, Deskflow?**\
No. Oink is a project started completely from scratch. It uses its own peer-to-peer (not client–server) protocol and is not compatible with other software KVMs.

**Do I have to designate one device as the controller?**\
No. Oink uses a peer-to-peer design: the keyboard and mouse connected to any device can control the other devices.

**Can I share trackpad gestures?**\
Yes, but trackpads on Windows have not been tested.

**Does it support clipboard sharing and drag and drop across operating systems?**\
Yes. The clipboard is synced across devices automatically, and you can drag text, images and files directly from one device to another — even straight into apps such as Chrome.

**Do I need to buy a license for personal or commercial use?**\
No. Oink is free software released under GPL-3.0-only with additional terms, so you can use it for any personal or commercial purpose without asking for any further license. If you distribute Oink or a modified version of it, you must provide the complete source code under the same license, keep the original author attribution and license notices, and mark your changes; under the additional terms you also may not use the Oink name to promote derived products. Modifying Oink only for your own use, without distributing it, carries none of these obligations.

## License

This project is licensed under [GPL-3.0-only](LICENSE) with [additional terms](LICENSE-ADDITIONAL-TERMS.md).
