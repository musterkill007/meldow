# Meldow

**English** · [简体中文](README.zh-CN.md) · [日本語](README.ja.md) · [한국어](README.ko.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/banner-dark.png">
  <img alt="Meldow — a shared workspace for Mac and Windows" src=".github/assets/banner-light.png" width="860">
</picture>

Use one keyboard and mouse across a desk full of Macs and Windows PCs. Place their displays on one canvas, drag files between apps and listen to several computers through one pair of headphones.

**0.4.0 is an independent development build.** Testing on physical Mac and Windows devices is still in progress. Use matching builds on all participating computers. Target systems are Apple silicon Macs running macOS 14.2 or later and x64 PCs running Windows 10 22H2 (build 19045) or later, including Windows 11.

## Set up a workspace

1. **Create a device group.** Find a computer on the local network or enter its IP address. Check the device and its group, then enter the six-digit pairing code when prompted. Repeat for each trusted computer. Group members can control this computer. Connections are authenticated and encrypted.
2. **Choose what to share.** Choose which devices share their keyboard, mouse and clipboard. On macOS, review each permission prompt for this build, including Accessibility, Input Monitoring and screen recording as needed. See the [privacy notice](PRIVACY.md).
3. **Arrange displays.** Drag displays to match your desk. Check the edge guides, then move the pointer across a shared edge to switch computers. Changes are saved to the active layout. Create separate layouts for different desks. If the emergency shortcut is enabled, hold Esc for five seconds to pause sharing across the group.
4. **Move content and audio.** Copy or drag text, images and files into supported apps. Choose a group audio output and send audio from several devices to it. Select the audio quality and configure microphone sharing separately.

## Extend a Mac desktop to Windows

On the Mac, choose **Open extended display** for an online Windows PC. Drag Mac windows onto the new virtual display. Only that display is captured and sent to the Windows viewer using H.264 over WebRTC. Keyboard and pointer input in the viewer returns to the Mac.

- **Follow window** uses the viewer’s physical pixel dimensions. **Fixed 1080p** keeps the resolution steady. In full screen, move to the bottom edge for the toolbar.
- The encoder scales the picture proportionally to fit a 3840 × 2160 pixel budget, with a 4096-pixel limit per side. Its target rate follows the monitor and resolution, up to 240 fps. Actual performance depends on the hardware and network.
- Each device can participate in one extended display session at a time. Closing an individual Mac window leaves the session active. Choose **Stop extended display** to end it. Remaining windows may move back to the main display in different positions.

## Switch builds or roll back

This build uses its own identity (`app.meldow.workspace`) and data directory. Pair again on first use.

1. Before installing, back up the previous installer and a copy of the app in a separate location. Keep its pairing data intact.
2. If asked to replace an existing `Meldow.app` or another installation with the same name, cancel. Use a separate test location or a test computer.
3. Before switching, quit the previous app and verify that its backup is stored separately. Run only one build at a time.
4. To roll back, stop the extended display, quit this build on every device and reopen the previous build with its original data.

## Build from source

Use Node.js 24.14.1, npm 11.11.0, Rust 1.99.0 and CMake with Xcode on macOS or MSVC and the Windows SDK on Windows. From the repository root, build the frontend and native binaries and run the tests.

```sh
npm ci
npm run -w apps/oink build
cargo build --workspace --locked
npm test -w apps/oink
cargo test --workspace --locked
npm run licenses:test
```

These commands leave installation and signing separate. See the [CI workflow](.github/workflows/ci.yml), [packaging entry point](build-support/package.py) and [Mac virtual microphone build](apps/audio-plugin/README.md). The virtual microphone driver requires a signed app with a configured team.

## Origin and license

Meldow is developed and maintained by [musterkill007](https://github.com/musterkill007). Report problems and request features in the [issue tracker](https://github.com/musterkill007/meldow/issues). Report security problems privately as described in the [security policy](https://github.com/musterkill007/meldow/security/policy).

Meldow is a modified version of [Oink](https://github.com/oinkvm/oink), © 2026 Hachiwii and contributors, and preserves its history. It is based on upstream commit `4101114` and has been developed independently since 2026-11-06. Changes include the extended display, the Meldow identity, interface, artwork and packaging, and fixes to input routing, the clipboard and file transfer. Modifications © 2026 musterkill007.

[GPL-3.0-only](LICENSE) and the [additional terms](LICENSE-ADDITIONAL-TERMS.md) apply. When distributing binaries, provide the complete corresponding source, retain the original attribution and notices, and identify modifications and dates. The upstream name may not be used for promotion or endorsement. See [NOTICE](NOTICE), [third-party licenses](THIRD_PARTY_LICENSES.md) and the [component inventory](third-party-licenses.json).
