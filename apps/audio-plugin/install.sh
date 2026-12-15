#!/bin/bash
# Runs as root only through privileged-bootstrap.sh, which verifies the payload first.
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
unset BASH_ENV ENV CDPATH
umask 022
[[ $EUID == 0 ]] || { echo 'Use the signed Meldow app to manage this driver.' >&2; exit 2; }
[[ "${OINK_MIC_INSTALL_VERIFIED:-}" == 1 ]] || { echo 'Run through privileged-bootstrap.sh.' >&2; exit 2; }
team='@MELDOW_APPLE_TEAM_ID@'
[[ "$team" =~ ^[A-Z0-9]{10}$ ]] || exit 2
identifier=app.meldow.workspace.microphone.driver
destination=/Library/Audio/Plug-Ins/HAL/MeldowWorkspaceMicrophone.driver
backup_root='/Library/Application Support/Meldow Workspace/AudioPluginBackups'
# Display-only progress: fixed root-owned directory, random token, atomic receipt.
progress() {
  case "$1" in verify|copy_plugin|remove_plugin|restart_audio|finish) ;; *) return 2 ;; esac
  [[ "${OINK_MIC_OPERATION_TOKEN:-}" =~ ^[a-f0-9]{32}$ ]] || return 0
  local directory=/private/var/run/meldow-workspace-microphone-progress
  [[ ! -L "$directory" ]] || return 2
  if [[ ! -d "$directory" ]]; then /bin/mkdir -m 755 "$directory"; fi
  [[ "$(/usr/bin/stat -f '%u:%Lp' "$directory")" == 0:755 ]] || return 2
  local receipt="$directory/$OINK_MIC_OPERATION_TOKEN.tmp"
  (umask 022; printf '{"token":"%s","step":"%s","detail":""}\n' "$OINK_MIC_OPERATION_TOKEN" "$1" > "$receipt")
  /bin/chmod 644 "$receipt"
  /bin/mv -f "$receipt" "$directory/status.json"
  printf 'OINK_MIC_STEP %s %s\n' "$1" "$SECONDS"
}

verify_driver() {
  local bundle="$1"
  [[ -d "$bundle" && ! -L "$bundle" ]] || { echo 'Refusing invalid microphone directory' >&2; exit 2; }
  [[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$bundle/Contents/Info.plist")" == "$identifier" ]] || { echo 'Unexpected microphone bundle ID' >&2; exit 2; }
  codesign --verify --strict -R "=identifier \"$identifier\" and anchor apple generic and certificate leaf[subject.OU] = \"$team\"" "$bundle"
}

mode="${1:-}"
progress verify
case "$mode" in
  install)
    source_bundle="${2:?Specify the built MeldowWorkspaceMicrophone.driver}"
    verify_driver "$source_bundle"
    ;;
  uninstall) ;;
  *) echo 'Usage: install.sh install <bundle> | uninstall' >&2; exit 2 ;;
esac
# The filename alone does not establish ownership. Never migrate other drivers.
if [[ -e "$destination" || -L "$destination" ]]; then
  verify_driver "$destination"
  mkdir -p "$backup_root"
  backup="$backup_root/$(date -u +%Y%m%dT%H%M%SZ)-$$-$(basename "$destination")"
  ditto "$destination" "$backup"
  echo "Previous plugin preserved at: $backup"
elif [[ "$mode" == uninstall ]]; then
  exit 0
fi
if [[ "$mode" == install ]]; then
  progress copy_plugin
  staging="$(mktemp -d /Library/Audio/Plug-Ins/HAL/.meldow-workspace-mic-XXXXXX)"
  trap 'rm -rf "$staging"' EXIT
  ditto "$source_bundle" "$staging/MeldowWorkspaceMicrophone.driver"
  chown -R root:wheel "$staging/MeldowWorkspaceMicrophone.driver"
  # coreaudiod reads the plugin as _coreaudiod. Set the modes explicitly: the
  # bootstrap clones its snapshot with cp under umask 077, so the copied
  # directories are 0700 and ditto would carry that into the HAL folder.
  chmod -R u=rwX,go=rX "$staging/MeldowWorkspaceMicrophone.driver"
  verify_driver "$staging/MeldowWorkspaceMicrophone.driver"
  rm -rf "$destination"
  mv "$staging/MeldowWorkspaceMicrophone.driver" "$destination"
else
  progress remove_plugin
  rm -rf "$destination"
fi
# User approved interruption of audio; launchd restarts the audio server.
progress restart_audio
killall coreaudiod
echo "Meldow microphone $mode complete."
