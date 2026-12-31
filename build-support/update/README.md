# Meldow platform update feeds

## Meldow Test

Use a branch with the Test product identity, Test signing workflow and the
pinned Test public keys. Start from `meldow-test-updates` to keep the Android
viewer. A branch made from the public release checkout alone builds a different
app. Preserve the Test bundle ID, MSI upgrade code and user data directories.

Before each build, advance `inhouse_version` in `packaging/identity.json` to an
unused numeric version. The tag will be `v<inhouse_version>-test`. Pick a higher
build than all previous Test builds, including drafts and jobs still running.
Review the English and Simplified Chinese notes in `.github/test-update-notes.json`.

For a draft, run **In-house test packages** on the desired Test branch.
For an update, bring the reviewed changes to `meldow-test-updates` and select
that branch. The CLI passes options
from the selected ref even when the default branch has an older form.

```sh
gh workflow run inhouse-packages.yml --ref meldow-test-updates -f build="$BUILD" -f delivery=publish
```

| Delivery | Result |
| --- | --- |
| `draft` (default) | Build a private draft with DMG, ZIP, MSI, source and checksums. Clients do not receive this build. |
| `publish` | Build and verify the draft, publish a GitHub prerelease and sign both Test feeds. With two releases available, hosted desktops try an upgrade from the previous release. |
| `verify` | Exercise the last two published builds on hosted desktops without publishing. Omit the build number. |
| `renew` | Renew the Windows manifest without replacing the installers. Omit the build number. |

The `meldow-test-updates` environment permits only the branch of the same
name. Only the read-only signing job uses this environment. The publishing
job receives signed metadata and verifies it without the signing keys. The
Mac and Windows update keys are independent of the production keys. The
workflow writes only two signed files to the `meldow-test-feed` branch.
Clients read the raw HTTPS URLs for this repository and branch. The stable
channel name inside those files belongs to `app.meldow.test`. The production
site, its signing environment and its renewal job remain independent.

Install a published Test DMG or MSI once when migrating from a manual-only
build. The app checks automatically and asks before downloading and restarting.
Mac updates use the ZIP that supplied the signed app in the DMG.
The Windows signed catalog retains up to 32 installers for rollback. Keep old
prereleases available. An installation with neither a cached rollback MSI nor
a signed entry for its current build requires a fresh manual install. A draft
by itself has no signed entry. Every publication refreshes the 30-day
Windows manifest. During a longer gap run `delivery=renew` before it expires.

## Public distribution on the default branch

Meldow ships with reporting disabled. Release owners control the update policy
in `packaging/update-trust.json`. The product identifier is
`app.meldow.workspace`. Each platform has an independent public key, epoch and
enablement switch. A missing repository, origin or key blocks an enabled feed.
A disabled build performs no automatic network checks. Meldow keeps its local
package verification path for offline installation.

Both platforms are enabled. The first real N→N+1 upgrade of each platform runs
between the first two public releases. The round with dedicated TEST keys that
this document describes was not run before that. The Mac package is signed with
the project's self-signed certificate. It has no Apple Developer ID signature
and Apple has not notarized it, so macOS asks a user to allow the first
installed copy by hand. Updates that Meldow installs afterwards need no such
step. Existing manual-only installations require one manual installation of a
feed-enabled Meldow build. Use Meldow's own account, feed address, keys and
signing certificate. Keep the upstream project attribution in [NOTICE](../../NOTICE).

## Release and privacy settings

The repository field identifies the approved GitHub `owner/repository`.
The `feed_origin` field is one of two forms, with a lowercase DNS name and no
credentials, port, trailing slash, query or fragment.

- `https://<account>.github.io/<repository>`, the project site that GitHub
  Pages serves for the repository. It needs no domain and no DNS record.
- `https://<host>`, a domain of the project's own.

Every installed copy keeps the address it was built with. A package released
with one address never finds a feed that later moves to another, so renaming
the account or the repository strands the copies already installed.
The distribution channels use these relative paths.

- `mac/v1/meldow-mac-1/{stable,beta}/appcast.xml`
- `windows/v1/meldow-win-1/{stable,beta}/manifest.json`

GitHub Actions evaluates each publishing gate on the default branch. Configure
the following repository variables only for the authorized Meldow repository.

| Variable | Effect |
| --- | --- |
| `MELDOW_RELEASE_REPOSITORY` | Must match both the executing repository and the checked-in repository. |
| `MELDOW_RELEASE_ENABLED` | Set to `true` to allow a manual package build and draft release. |
| `MELDOW_UPDATE_FEEDS_ENABLED` | Set to `true` to allow site setup, manual feed publishing and renewal of enabled Windows catalogs. |
| `MELDOW_UPLOAD_SYMBOLS` | Leave unset. The upload of debug symbols needs the reporting address, which a release is built without. |

The Mac package is signed with the certificate in the repository secrets
`MELDOW_INHOUSE_SIGNING_P12` and `MELDOW_INHOUSE_SIGNING_PASSWORD`. Test
packages and releases share it, so the privacy grants of a Mac carry over
between them. `packaging/identity.json` records its SHA-1 as
`signing_certificate_sha1`. A release and the Mac feed refuse a package signed
with any other certificate. Replacing the certificate makes every user grant
the permissions again, so change the secret and the recorded SHA-1 together
and only when the certificate is lost. For SignPath, provide
the `MELDOW_SIGNPATH_API_TOKEN` secret together with the
`MELDOW_SIGNPATH_ORGANIZATION_ID` and `MELDOW_SIGNPATH_PROJECT_SLUG` variables,
or leave all three empty for an unsigned MSI.

Leave `MELDOW_REPORT_DSN` empty. The self-signed Mac package is built without
reporting, both packages of a release must agree, and a release stops before
compiling when the DSN is set.

## GitHub Pages and DNS

1. In the approved repository's Pages settings, select GitHub Actions as the
   source. A project site, `https://<account>.github.io/<repository>`, needs
   nothing more. For a domain of the project's own, verify its ownership, set
   the custom domain to the hostname in `feed_origin` and point its DNS CNAME
   to the owner's Pages hostname. Keep the DNS entry unproxied during verification.
2. Create a fine-grained token limited to **Contents read/write** for the approved
   repository. Store it as `MELDOW_UPDATE_FEED_WRITER_TOKEN` in Actions secrets.
   Set an expiration and a renewal reminder. Restrict the writer to regular
   fast-forward updates of `update-feed-state` using branch rules. Protect the
   default branch and block force pushes and deletion on the state branch.
3. Restrict the `release`, `macos-update-publishing` and `github-pages`
   environments to the trusted default branch. Keep any required reviewer
   approvals. Pages uses OIDC and the Pages write permission.
4. The release owner initializes the data-only branch **once** from the reviewed
   checkout. Verify the exported repository name against the trust file before
   pushing. Never reinitialize or overwrite an existing state branch.

```sh
set -eu
repo=$(PYTHONPATH=build-support/update python3 -c 'import feed; print(feed.repository(feed.configuration()))')
state_dir="$(mktemp -d)/feed-state"
python3 build-support/update/feed_site.py init --output "$state_dir"
git -C "$state_dir" init --initial-branch=update-feed-state
git -C "$state_dir" add registry.json site
git -C "$state_dir" commit -m "Initialize disabled Meldow update feed state"
git -C "$state_dir" remote add origin "https://github.com/$repo.git"
git -C "$state_dir" push origin HEAD:update-feed-state
```

Only the release owner runs these provisioning commands. The data branch must
never supply executable code. See GitHub's [custom-domain setup](https://docs.github.com/en/pages/configuring-a-custom-domain-for-your-github-pages-site/managing-a-custom-domain-for-your-github-pages-site)
and [Actions publishing](https://docs.github.com/en/pages/getting-started-with-github-pages/configuring-a-publishing-source-for-your-github-pages-site).

### First deployment and HTTPS readiness

The owner dispatches **Bootstrap disabled update site** from the default branch.
The job accepts only the original disabled snapshot and deploys its landing page
with no signing key, writer token or state mutation. A project site is served
over HTTPS at once. For a domain of the project's own, the snapshot also holds
the CNAME file. Wait for DNS and certificate verification and enable
**Enforce HTTPS**. Then check the endpoints.

```sh
repo=$(PYTHONPATH=build-support/update python3 -c 'import feed; print(feed.repository(feed.configuration()))')
base=$(PYTHONPATH=build-support/update python3 -c 'import feed; print(feed.base())')
gh api "repos/$repo/pages" --jq '{status,https_enforced,https_certificate}'
curl --fail --show-error "$base"
curl --head "${base}mac/v1/meldow-mac-1/stable/appcast.xml"
curl --head "${base}windows/v1/meldow-win-1/stable/manifest.json"
```

The landing page must return 200 with a publicly trusted certificate.
Both feed URLs must return 404 before first publication. Subsequent publication
requires HTTPS readback of the exact bytes. Resolve any DNS, CAA and certificate
issues before proceeding. See [GitHub's HTTPS guidance](https://docs.github.com/en/pages/getting-started-with-github-pages/securing-your-github-pages-site-with-https).

## Mac signing key

Only the release owner may provision the production key. From a reviewed
checkout on the owner's Mac, use `python3 build-support/update/setup-macos-key.py`.
The helper checks the repository and origin, verifies pinned Sparkle 2.9.6 and
uses `generate_keys --account Meldow-mac-1`. It retains the seed in the login
Keychain and sends it through stdin to the approved repository's protected
`release` environment as `MELDOW_SPARKLE_ED25519_PRIVATE_KEY`. Keep an encrypted
backup of that Keychain. Reusing the dedicated account is supported. A different
public root requires a separate reviewed rotation.

Commit only the public key in `packaging/update-trust.json`. Verify that
enablement is unchanged. Feed-enabled Mac bundles embed the key as
`SUPublicEDKey` and use the same approved origin as the feed verifier.
Disabled bundles omit the feed URL and key. Production signing material stays
outside qualification builds. CI passes the seed to the official signer via
`--ed-key-file -`. The offline `mac-appcast.py` hook also supports Keychain signing.

## State and transaction

Protect `update-feed-state` against force-push and restrict writes to the feed
writer identity (`MELDOW_UPDATE_FEED_WRITER_TOKEN`). The branch is data only. Initialize
`registry.json` with explicit disabled platforms, revision 0 and Windows slots.

```json
{
  "schema": 1,
  "revision": 0,
  "platforms": {
    "mac": {"enabled": false, "revision": 0, "files": {}},
    "windows": {"enabled": false, "revision": 0, "files": {}}
  },
  "feeds": {
    "meldow-win-1": {
      "stable": {"records": [], "last_allocated": 0, "manifest_sha256": null},
      "beta": {"records": [], "last_allocated": 0, "manifest_sha256": null}
    }
  }
}
```

Start `site/` with a static `index.html` landing page. For a domain of the
project's own it also holds `CNAME` with the approved feed hostname. A project
site has no such file. The site has no platform feeds yet. `records/` holds public
content-addressed Windows release records. Configure the Pages custom domain,
DNS and HTTPS separately. CNAME alone does not configure the service.

`publish-macos-feed.yml` and `publish-windows-feed.yml` are independent reusable
workflows called from trusted default-branch release controllers. They consume
artifacts from the same run. Build/signing/provenance verification and real
qualification precede those calls. Strings in a downloaded record are not proof
of qualification. Publishers have separate protected environments. The Mac job
never accesses a Windows epoch or signing secret.

`renew-windows-update-manifests.yml` runs daily at 03:17 UTC. Disabled Windows
catalogs skip before entering the signing environment. An enabled catalog with
missing trust fails. Renewal may only extend expiry and sequence of the unchanged
Windows catalog. It never creates a Mac feed. Windows TTL remains 30 days, with
renewal at 21 days remaining. Daily successful readback refreshes the host
heartbeat even when the signed Windows bytes do not need renewal. Mac has no
Windows TTL or sequence dependency.

Every state writer uses concurrency group `meldow-update-feed-publish`. Windows
reserves sequences and commits metadata before signing, so a failed allocation
is not reused. Signed candidates carry the platform revision they observed.
`deploy-feed.yml` takes the lock, reads the latest complete snapshot, verifies
signatures and packages, and replaces only the nominated prefix. The other
platform's bytes survive exactly. Absent prefixes remain absent. Deletion is not
part of this API and requires a separate reviewed operation. Older candidates,
changed reservations, and non-increasing builds/sequences are rejected.

Deployment contains no signing environment or key. It uploads the old snapshot
for rollback, deploys the merged snapshot, reads back exact bytes on the public
host (and checks absent platforms return 404), then commits state with a normal
fast-forward Git push as CAS. Deployment, readback or state-CAS failures redeploy
the frozen prior snapshot and verify its bytes. Rollback failure is reported as
failure. It must be repaired from that prior snapshot before another publication.
The pinned Pages action waits for the deployment API's `succeed` status before
readback. Every publication and rollback readback sends `Cache-Control: no-cache`
to revalidate canonical URLs. Pages caches responses for ten minutes. The shared
heartbeat from an immediately preceding platform publication must not be accepted
as the current origin snapshot. API success does not prove canonical URL
visibility. Deployment and rollback readback record each URL, expected/actual
digest, Age, Cache-Control, X-Cache, X-Served-By and ETag. Only the
already-verified snapshot being replaced (or its known absence) is treated as
a propagation transition, bounded to the Pages 600-second cache lifetime plus
30 seconds. Unknown origin bytes and HTTP failures fail immediately. If a
failed earlier deployment left other canonical cache bytes, only an exact
target digest from the cold probe permits waiting for convergence. The
canonical URL must still match before acceptance. A unique query probes origin
visibility for diagnostics. It never substitutes for a complete exact readback
of canonical client URLs. The same protocol verifies the frozen signed rollback
snapshot. No candidate is committed until every canonical URL matches in a
complete round.
A canceled runner or unavailable Pages service cannot guarantee remote rollback.
The stored parent and previous-feed artifact remain recovery inputs.

## Draft packages and publish approved release notes

1. Finalize the localized language map in `.github/update-notes.json` on
   the trusted default branch. Use `channel: stable` and `severity: normal`
   or `critical`. Each line contains one plain-text user-visible change.
   Validate with the release publisher before building.

   ```sh
   PYTHONPATH=build-support/update python3 -c 'import published_release; published_release.update_notes()'
   ```

2. Reserve a monotonically increasing build shared by both platforms.
   Dispatch **Release packages** on the default branch. The result is a
   **draft** containing the self-signed Mac ZIP, the MSI, `release.json`,
   the source archive and `SHA256SUMS`. The initial body comes from
   `.github/release-notes.txt`. Tell users there how to allow the Mac app and
   the unsigned installer.
3. Review the installer hashes, product identity, signatures,
   permissions, licensing and real upgrade results before approving publication.
   Publishing the GitHub release leaves the signed update catalogs unchanged.
4. Once a stable release is public, dispatch **Seed published stable release
   feeds** with its exact tag and desired platform. Keep the approved notes
   unchanged for every attempt at this build. The trusted default-branch
   commit supplies the notes and release code. Tagged code and state branch
   files are treated as data only.

The signer requires English and Simplified Chinese, with up to 32 unique
case-insensitive tags matching `[A-Za-z]{2,3}(-[A-Za-z0-9]{2,8})*`. Each
translation is limited to 16 KiB and must pass the control-character checks.
Clients try the UI language and its parent tags before falling back to English.
Packages embed the approved language map. Windows signs it into the manifest
and records, while Mac uses the signed appcast's `meldow:releaseNotes` field.
The feed publisher ignores previous `update.json` assets. Manifest renewal
retains existing notes. Installer hashes remain bound to the release record
and checksums. Private symbols remain separate from release assets.

The dispatcher and both publishers validate the live release and reject drafts
and prereleases. To recover a partial publication, choose only the uncommitted
platform using `platform=mac` or `windows`. Use `both` when both are pending.
The platform-specific catalog and sequence guards reject already-committed
builds. Disabled feeds skip before accessing signing keys.

The Mac signer verifies the approved release tag is an ancestor of the default
branch. It checks the version, build, approved repository and origin, source
tree, public root and the code signature of the downloaded app against the
project's signing certificate. Sparkle signs the exact ZIP and final appcast. Both signatures are
checked against the committed public key. The stable feed retains historical
entries, and beta subscribers receive stable builds unless a newer beta is
already qualified. A same-run artifact carries only the signed candidate and
qualified catalog to the deployment job.

The candidate includes `site/mac/v1/meldow-mac-1/stable/appcast.xml` and
`catalog.json` keyed by complete relative path. Catalogs bind the arm64
architecture, build, version, URL, length, SHA-256, signing certificate
and qualified build. If verification fails, inspect the rollback before retrying.

The reusable workflow callers forward `MELDOW_SPARKLE_ED25519_PRIVATE_KEY`
and `MELDOW_WINDOWS_UPDATE_ED25519_PEM` by name to their respective signing
jobs. Keep private keys in the protected `release` environment. Signers reject
empty values before invoking cryptographic tools.

## Settings and qualification

Enabled feeds default to **stable / automatic checks / notify**. Preferences
contain only `checks_enabled` and `channel`. Checking never downloads or installs a candidate. The user
explicitly downloads it, then clicks Install when its typed phase is Ready.
Manual Check is never rate-limited. Concurrent requests share the queued or
active check and its status/events result. A completed check can be refreshed
immediately. Only background checks use the daily scheduling interval.
Install immediately interrupts input, audio (including silent open streams),
drag/promises, clipboard/file transfer and other sharing work. It never waits
for an idle interval, session unlock or activity completion. The backend closes
new-work admission, releases held input through an injection fence, restores
source mute while suspending audio, and temporarily suspends its provider before
replacement/relaunch. Failed cleanup/integration or another installer produces
a bounded explicit failure. No hidden retry or WaitingForIdle continuation.
Aborted preparation reopens admission and reconciles audio without changing the
user's forwarding preferences or exit selection.

An offer can stay on the screen for days, and the feed may name a newer build by
then. Download therefore looks at the feed first when the offer is older than
ten minutes, the time for which the feed host may serve a cached copy, and
takes the build that this look finds. The person sees one download. On the Mac a
look that fails ends as a network failure with Retry. The Windows service
downloads the offer it holds when the look fails. A package that is already
downloaded is installed as it is.

Sparkle's installer waits without a time limit for the Mac backend to end, and
its helper asks for that end with one quit request. The backend does not depend
on that request. Once the installer reports that it waits, an approved
installation stops the backend the ordinary way, and a quit request that still
arrives waits for the end of that stop.

There is **no production automatic-install setting, IPC command or CLI option**.
Qualification automation belongs only to the external TEST harness, which polls
normal status and explicitly sends Check, Download and Install(expected_build)
against the installed TEST build. It uses the same immediate Install path as a
click, without synthetic input, an automatic-mode preference or a safety bypass.
Stored policies with unknown fields (including a removed mode) are invalid under
the existing strict parser. There is no migration for unreleased TEST state.

Enabled builds use native update IPC. Disabled builds perform no network
update checks. With automatic checks on, the backend checks once a day and the
interface asks for a check whenever the main window opens. A new version opens
the update dialog by itself once. Mac settings apply per user. Windows settings
are machine-wide and require administrator permission. The package pipeline
rejects the removed idle-install phase/policy in both executable and frontend
content.

Before enabling Mac trust, use **TEST** Ed25519 material and an external test
source export with a compiled loopback feed, never the production root or feed.
Sparkle 2.9.6 permits EdDSA-signed HTTP on local networks (SPUUpdater's security
check explicitly warns rather than rejects). Qualification alone may add
`NSAllowsLocalNetworking` in its TEST plist. Production content checks forbid
ATS exceptions. No runtime URL/key override is added. Get approval of the real
Mac/path first. The install owner installs test N. The tester drives the custom
Sparkle bridge via IPC, verifies N→N+1 download/signature/interruption/fence/swap/relaunch,
and verifies a rejected/corrupt update leaves the previous app usable, provider
state connected, and input/admission restored. A rejection before replacement
is distinct from post-install health rollback. Sparkle does not implement the
Windows health journal. Record exactly which failure stage was qualified.
Only the install owner restores the user's accepted build. No input injection,
CA/root-trust changes or production endpoint publication. Stop the test server,
unregister only test/staging bundles, and remove test archives/cache afterward.
Never label pure tests or packaging smoke as real Sparkle qualification.

## Windows candidate

The Windows reusable publisher takes `release_tag`, fetches the final published
`release.json` and MSI, and binds them to the fetched tag's commit and exact
source-tree digest using trusted default-branch code. The signing job reads
validated notes from `.github/update-notes.json` in the dispatch's pinned
default-branch checkout, independently of the package assets. Native MSI
inspection checks the embedded inventory. Ed25519 metadata/package signatures
are mandatory. Authenticode/SignPath pins are additionally enforced when
configured. An empty reviewed pin list permits unsigned Windows packages.
No arbitrary path/URL/key/command line can enter the SYSTEM updater through IPC.

Windows package URLs in a verified manifest may use **any HTTPS host**, including
R2 or another CDN. Neither repository release paths nor redirect hosts are pinned
in installed clients. Every redirect hop must remain HTTPS, contain no userinfo
or credentials, and stay within five redirects. Query strings, object paths and
HTTPS ports are allowed. The manifest itself remains on the fixed update host.
The authority to install comes from the pinned Ed25519-signed manifest and the
downloaded package's exact SHA-256 and size (plus its Ed25519 signature), checked
before staging or use. HTTPS or a package host is never an independent trust root.
A compromised package host can deny service but cannot substitute accepted bytes
without the signing key. Optional Authenticode pins still add their own check.
The Mac controller likewise delegates enclosure downloads to Sparkle without a
package-host allowlist. Its signed feed/archive checks remain authoritative.

The Windows service runs as LocalSystem, whose own Internet settings are empty.
It sends the manifest and package requests through the HTTP proxy that a
logged-in user has turned on in the Windows Internet settings, and directly when
no proxy is set or the proxy does not carry the request. The service reads the
setting from that user's registry hive; no address arrives through IPC. A proxy
carries HTTPS only, so it has the standing of a package host: it can deny
service and cannot substitute accepted bytes. Automatic configuration scripts,
SOCKS entries and proxies that ask for a password are not read. Sparkle uses the
macOS system proxy settings by itself.

Windows treats administrators and SYSTEM as trusted. Ordinary users cannot write
the maintenance directory or its records. Package verification occurs once after
download, and MSI/cabinet inspection once before staging the protected plan. The
worker checks manifest freshness immediately before MSI, holds the staged MSI
read-only during use, and uses one product/hash/removal authorization record with
the effective SYSTEM caller and maintenance lock. There are no worker identity,
journal-hash or ancestor-ACL bindings, duplicated lock handles or guardian leases.
MSI owns native rollback. The worker owns post-install health, rollback and its
recovery task. See [the admission contract](../../docs/release/windows-msi-admission.md).

The user-only command is `python3 build-support/update/setup-windows-key.py`.
Its `MELDOW_WINDOWS_UPDATE_ED25519_PEM` secret belongs to the **release**
environment. Only the public root is committed and enablement remains off until
qualification approval. The publisher uses the existing protected stage/worker,
signed records and sequence CAS. Registration verifies public immutable asset
bytes again. Receipts use `source_tree_sha256`. Signed manifests use
`sourceTreeSha256`. Both bind the same 64 lowercase hexadecimal digest.
Authenticode roots, when configured, are SHA-256 of SubjectPublicKeyInfo, never
certificate holder names. Production signing material is never used for tests.

## Verification

Run `python3 -m unittest discover -s packaging/tests -p 'test_*feed*.py'` and
`cargo test -p oink-update`. `test_mac_appcast.py` additionally tests bilingual
Sparkle XML and the pinned native signer when `SPARKLE_TEST_SIGN_UPDATE` is set.
All signing fixtures use public RFC 8032 test material, never production keys.

`python3 build-support/update/sparkle-trial.py --sparkle-cache <cache> --work <new folder>`
runs the Mac driver against the real Sparkle. It first runs the isolated tests
in `crates/oink-agent/native/update-tests.m`. Then Sparkle updates a small
application (`update-trial.m`), which follows the backend's side of an update,
from a signed feed on the loopback address. The scenarios cover a quit request
that arrives, one that is lost, and a download that finds a newer build. The
trial needs a logged-in desktop, starts Sparkle's installer and helper, and
removes its own state at the end. Pass `--background-only` on a computer in use.
CI does not run it. The application stands in for the backend, so the trial is
no proof of an installed Meldow.

`feed.py monitor` is the Windows expiry/sequence monitor. Run it independently
of Actions with persistent seen-sequence state. The 14/7-day expiry and 48-hour host
heartbeat thresholds alert the release owner. A disabled Windows platform is
reported as skipped. `feed_site.py verify-public --state <snapshot>` verifies
both enabled platforms and absent prefixes. Pass `--platform mac` or
`--platform windows` for separate platform monitoring. A host heartbeat does not imply
Windows availability, and Mac publication does not renew Windows metadata.
Real signed upgrades, rollback, permissions and CDN readback remain release
qualification. Local pure tests do not claim those actions occurred.

### Installer asset filenames

New packages use `Meldow-<version>-windows-x64.msi` and
`Meldow-<version>-macos-arm64.zip`, without a separate build suffix.
In-house versions already include `-inhouse.<build>` and remain unique.
Build ordering and embedded metadata are unchanged. Release assembly, checksums,
Windows manifests and Sparkle enclosures use the asset name from `release.json`.
Retain support for historical names when publishing or retaining old releases.
See `docs/design/auto-update.md` for legacy client capability/notes constraints.
