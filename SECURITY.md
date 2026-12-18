# Security policy

Meldow shares keyboard and pointer input, the clipboard, files, audio and screen content between the computers in a device group. It also installs a system service on Windows. Report security problems privately.

## Report a vulnerability

Use [private vulnerability reporting](https://github.com/musterkill007/meldow/security/advisories/new) on GitHub. Do not open a public issue or pull request for a suspected vulnerability.

Include the following:

- The Meldow version and build number from the About window, and the operating system version of each computer involved.
- What an attacker needs beforehand, such as access to the same network, a local account or membership of the device group.
- Steps to reproduce the problem and the result you observed.
- Logs or a proof of concept, if you have them. Check diagnostic exports for private data before attaching them.

Meldow is maintained by one person, so a reply can take several days. Keep the details private until a fix is published.

## Supported versions

Only the latest build receives security fixes. Use matching builds on all computers in a group.

## Scope

Reports are welcome for any part of Meldow, including the following:

- Pairing, device authentication and the encrypted connections between group members.
- Discovery on the local network.
- The Windows service and installer.
- The macOS helpers, File Provider extension and virtual microphone.
- Clipboard sharing, file transfer and the extended display.
- Update checks and downloads.

Members of a device group can control each other’s computers. That is how Meldow works and is not a vulnerability by itself.

## Upstream project

Meldow is a modified version of another project, which [NOTICE](NOTICE) names. Report problems in Meldow here, not to the upstream project. If the problem may also affect upstream, say so in your report.
