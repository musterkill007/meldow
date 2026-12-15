# Meldow virtual microphone

The Audio Server (HAL) plugin exposes **Meldow Microphone** and a hidden feed
output. The bundle/executable are `MeldowWorkspaceMicrophone.driver` / `MeldowWorkspaceMicrophone`,
with factory `MeldowWorkspaceMicrophoneFactory` and bundle ID `app.meldow.workspace.microphone.driver`.
Device UIDs are `app.meldow.workspace.microphone.input.v1` and `.feed.v1`; the model
UID is `app.meldow.workspace.microphone.v1`. The input remains eligible as the default
input; the feed remains hidden. Audio formats and the read-only `AcID` ABI are unchanged.

Installation and removal are limited to `MeldowWorkspaceMicrophone.driver`.
Both verify the bundle ID and signing team before replacing or removing a
driver. Backups stay outside HAL. Audio routing uses only the Meldow UIDs.
Existing drivers and their device identifiers remain independent.

`build.sh <absolute build directory> <source-tree SHA256>` builds and runs the
loopback and identity tests. The identity test loads the driver into its own
process, without HAL registration or StartIO. Neither test installs anything.
`packaging/macos/build.py` builds this component and signs it using the existing
Developer ID Application flow with `MELDOW_APPLE_TEAM_ID` before signing the
outer app. Local builds without a team have no installation privileges.
The pinned libASPL dependency and all three upstream license texts are recorded
in the native license inventory.

Installation and removal are explicit local user actions. The agent verifies the
outer application's seal, fixed identifiers/team, installer and source-tree
provenance before asking macOS for administrator authorization. The embedded
bootstrap copies the application to a private root-owned staging directory,
verifies that immutable copy again, and executes its sealed installer. Installation
restarts system audio and briefly interrupts calls. No startup, discovery or
network message can invoke the installer.

An already installed old plugin is left untouched until the user chooses an
operation. Normal virtual input operation uses only CoreAudio I/O and read-only
consumer observation; microphone hardware capture remains demand-driven.
