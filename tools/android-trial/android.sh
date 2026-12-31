#!/usr/bin/env bash
# This fixture installs a disposable WebView host and drives only its own CI emulator.
set -euo pipefail
if [[ ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted ||
      ${RUNNER_OS:-} != Linux || ${RUNNER_ARCH:-} != X64 || ! -e /dev/kvm ]] ||
   ! grep -qx 'VERSION_ID="24.04"' /etc/os-release; then
  echo 'A fresh GitHub-hosted Ubuntu 24.04 x64 VM with KVM is required.' >&2
  exit 1
fi

here="$(cd "$(dirname "$0")" && pwd)"
sdk="${ANDROID_HOME:?}"
export JAVA_HOME="${JAVA_HOME_17_X64:-$JAVA_HOME}"
export PATH="$JAVA_HOME/bin:$sdk/cmdline-tools/latest/bin:$sdk/platform-tools:$sdk/emulator:$PATH"
export ANDROID_SERIAL=emulator-5554
scratch="$(mktemp -d "${RUNNER_TEMP:?}/android-view.XXXXXX")"
export ANDROID_AVD_HOME="$scratch/avd"
mkdir "$ANDROID_AVD_HOME"
cd "$scratch"
cleanup() {
  if [[ -n ${machine:-} ]] && kill -0 "$machine" 2>/dev/null; then
    timeout 8 adb -s "$ANDROID_SERIAL" emu kill >/dev/null 2>&1 || kill -TERM "$machine" || true
    wait "$machine" || true
  fi
  cd "$here"
  rm -r -- "$scratch"
}
trap cleanup EXIT
if [[ ! -w /dev/kvm ]]; then
  sudo chgrp "$(id -g)" /dev/kvm
  sudo chmod g+rw /dev/kvm
fi

image='system-images;android-35;google_apis;x86_64'
sdkmanager --install 'platform-tools' 'platforms;android-35' 'build-tools;35.0.0' \
  'emulator' "$image" >sdk.log || { tail -15 sdk.log; exit 1; }
export PATH="$sdk/build-tools/35.0.0:$PATH"
echo no | avdmanager create avd -n meldowtrial -k "$image" -d pixel_5
adb start-server
if adb devices | grep -q '^emulator-5554[[:space:]]'; then
  echo 'A different emulator already occupies the test port.' >&2
  exit 1
fi
emulator -avd meldowtrial -port 5554 -accel on -gpu software -no-window -no-boot-anim \
  -no-snapshot -no-audio -no-metrics -camera-front none -camera-back none \
  -cores 2 -memory 3072 >emulator.log 2>&1 &
machine=$!

# Use the installed SDK directly. No Gradle, Maven artifacts or product signing keys.
api="$sdk/platforms/android-35/android.jar"
mkdir classes
javac --release 8 -cp "$api" -d classes "$here/Trial.java"
d8 --min-api 28 --lib "$api" --output . classes/app/meldow/mobiletrial/*.class
aapt2 link -I "$api" --manifest "$here/AndroidManifest.xml" -o trial.apk
zip -q trial.apk classes.dex
zipalign -f 4 trial.apk aligned.apk
keytool -genkeypair -keystore temporary.jks -storepass temporary -keypass temporary \
  -alias trial -dname 'CN=Android Trial' -keyalg RSA -keysize 2048 -validity 1
apksigner sign --ks temporary.jks --ks-pass pass:temporary aligned.apk

for _ in {1..120}; do
  kill -0 "$machine" 2>/dev/null || { tail -24 emulator.log; exit 1; }
  if [[ "$(timeout 5 adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" == 1 ]]; then
    break
  fi
  sleep 2
done
[[ "$(adb shell getprop sys.boot_completed | tr -d '\r')" == 1 ]] || { tail -24 emulator.log; exit 1; }
adb emu avd name | tr -d '\r' | grep -x meldowtrial
adb shell input keyevent KEYCODE_WAKEUP
adb shell wm dismiss-keyguard
adb shell settings put system screen_off_timeout 600000
adb install -t aligned.apk
# AVD boot completion can precede interface setup by several seconds. WebRTC
# needs an address even when the emulator page travels over ADB reverse.
for _ in {1..25}; do
  if adb shell ip -4 route get 10.0.2.2 2>/dev/null | grep -q 'src '; then
    break
  fi
  sleep 1
done
python3 -u "$here/drive.py"

# This second peer sends the same prerecorded pictures as the Rust desktop
# trial. No codec or HTTP endpoint is supplied by the test page.
python3 -m pip install --disable-pip-version-check --quiet --no-cache-dir \
  --only-binary=:all: --target "$scratch/peer" 'aiortc==1.14.0' 'av==16.1.0' 'aiohttp==3.13.5'
PYTHONPATH="$scratch/peer" python3 -Bu "$here/h264.py"
