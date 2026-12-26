# Meldow

**English** · [简体中文](README.zh-CN.md)

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset=".github/assets/workspace.svg#still">
    <img src=".github/assets/workspace.svg" alt="One keyboard and mouse control both computers. The pointer crosses from Windows to the Mac and drags a Mac window onto the Windows screen." width="860">
  </picture>
</p>

**Control your Mac and Windows PC with one keyboard and mouse.** Move the pointer across the edge of a screen and your keyboard follows. Copy a link on your Mac and paste it in Windows, drag files between computers, or listen to both through one pair of headphones.

**Use your Windows PC as a second display for your Mac.** Drag a Mac window onto the Windows screen and keep working in it with the PC’s keyboard and mouse.

## Install

Download the latest version from the [releases page](https://github.com/musterkill007/meldow/releases/latest). Meldow runs on Apple silicon Macs with macOS 14.2 or later and on x64 PCs with Windows 10 22H2 (build 19045) or later, including Windows 11. Install the same version on every computer of a group.

- **Mac.** Download the file whose name ends in `macos-arm64.zip`, unzip it and drag `Meldow.app` into the Applications folder in Finder. Meldow is signed with the project's own certificate and Apple has not notarized it, so macOS refuses the first start. Open the app once and close the message. Then open System Settings, go to Privacy & Security and choose **Open Anyway** in the Security section.
- **Windows.** Download the file whose name ends in `windows-x64.msi` and open it. The installer carries no publisher signature. In the SmartScreen window, choose **More info** and then **Run anyway**.
- **Updates.** Meldow checks GitHub for new versions and tells you when one is available. It downloads and installs an update only when you choose to.

## Set up a workspace

1. **Create a device group.** Find a computer on the local network or enter its IP address. Check the device and its group, then enter the six-digit pairing code when prompted. Repeat for each trusted computer. Group members can control this computer. Connections are authenticated and encrypted.
2. **Choose what to share.** Choose which devices share their keyboard, mouse and clipboard. On macOS, Meldow leads you through the permissions it needs, including keyboard and mouse control, system audio recording and screen recording. See the [privacy notice](PRIVACY.md).
3. **Arrange displays.** Drag displays to match your desk. Check the edge guides, then move the pointer across a shared edge to switch computers. Changes are saved to the active layout. Create separate layouts for different desks. If the emergency shortcut is enabled, hold Esc for five seconds to pause sharing across the group.
4. **Move content and audio.** Copy or drag text, images and files into supported apps. Choose a group audio output and send audio from several devices to it. Select the audio quality and configure microphone sharing separately.

A second tool that syncs the clipboard between the same computers, such as the cross-device copy and paste of an input method, hands every copy back to Meldow on the other computer. From version 0.4.3 on, Meldow recognises text and pictures that come back this way and does not send them again. It does not recognise other files, such as a screen recording, so a paste can then give an older file. When that happens, turn the feature off on one of the computers.

## Extend a Mac desktop to Windows

- **Start from the Mac.** In the device list, find an online Windows PC and select **Open extended display**.
- **Start from Windows.** On the Mac, open the PC’s device menu and select **Allow display requests and input from this device**. Then select **Show the extended desktop from [Mac name]** in the Windows device list.

Drag one or more Mac windows onto the new virtual display. Meldow captures only that display, encodes it in H.264 and streams it to the Windows viewer over WebRTC. The viewer sends keyboard and mouse input back to the Mac.

- **Follow window** uses the viewer’s physical pixel dimensions. **Fixed 1080p** keeps the resolution steady. In full screen, move to the bottom edge for the toolbar.
- The encoder scales the picture proportionally to fit a 3840 × 2160 pixel budget, with a 4096-pixel limit per side. Its target rate follows the monitor and resolution, up to 240 fps. Actual performance depends on the hardware and network.
- Each device can participate in one extended display session at a time. Closing an individual Mac window leaves the session active. Choose **Stop extended display** to end it. Remaining windows may move back to the main display in different positions.

## Let an AI program operate another computer

Claude Code or another AI program on one computer of the group can see the screen of another one, a Windows PC or a Mac, and use its mouse and keyboard.

1. On the computer to be operated, open Settings, go to **Input** and turn on **Let AI operate this computer**. It turns off again after a lock, a restart or a Meldow update. A Mac also needs the permissions for keyboard and mouse control and for Screen Recording. If one of them is missing, turning the switch on opens it in System Settings. Both are also listed under **Permissions** in the settings.
2. On the computer with the AI program, add Meldow to Claude Code once. Other programs that support MCP start the same `meldow-agent mcp` command.
   ```sh
   # On a Mac
   claude mcp add --scope user meldow -- /Applications/Meldow.app/Contents/MacOS/meldow-agent mcp
   # On Windows
   claude mcp add --scope user meldow -- "C:\Program Files\Meldow Workspace\meldow-agent.exe" mcp
   ```
   After Meldow is updated, start a new Claude Code session or reconnect Meldow with `/mcp`. On Windows, open Meldow before the AI program, and reconnect whenever Meldow was reopened.
3. Tell Claude what to do, for example “Open Notepad on my Windows PC and write a shopping list”.

Leave the keyboard and mouse of a computer alone while an AI program works on it, also for controlling another computer from it. There is only one pointer and one keyboard, so your input and the AI’s would mix: a key you hold changes its clicks, and what you type can land in the field it has just clicked.

To stop the AI, turn the switch off, pause sharing or lock the screen on the computer it operates. It carries out no further step. The step it is in may still finish or be cut short, so a text can end half way. Stopping the AI program, or pausing sharing on the computer it runs on, only keeps further calls from going out. The steps of a call that is already under way are still carried out, which usually takes a few seconds.

While this is on, any program on the group’s other computers can use it. The AI program receives pictures of the screen and the list of your devices, and normally passes them on to its provider. Only you can operate the lock screen. The same goes for Windows security prompts in their default setting, which dims the desktop. Before it types text, a Mac switches its keyboard to a Latin layout and leaves it there. A Mac without any Latin layout types the text through the input method in use. Apple’s Pinyin lets it pass unchanged, and others are untried.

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
