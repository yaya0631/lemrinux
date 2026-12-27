# Updates and releases

This document records how Lemrinux checks for updates, installs them for every
Linux edition, signs its APT repository and ships a release. The checklist at
the bottom is mandatory for every future change.

## Channels and release feed

- **Stable** follows final GitHub releases (`v2.7.0` and later tags).
- **Beta** follows prereleases (`v2.7.0-beta.1`). Prereleases are marked as
  GitHub pre-releases and tagged with a SemVer prerelease suffix.
- The app reads `https://api.github.com/repos/yaya0631/lemrinux/releases`
  only when the user checks or at startup when "Check at start" is enabled.
  It accepts asset links only from this repository's release downloads and
  requires a published SHA-256 digest and positive size for downloads.
- Switching channel installs the other edition or suite; it is not an
  automatic background switch.

## How each edition updates

| Edition | Detection | Install path |
| --- | --- | --- |
| Source checkout | Executable under `target/debug` or `target/release` | Opens the verified GitHub release page. |
| AppImage | `$APPIMAGE` points to a file | Downloads the release `.AppImage` over HTTPS, verifies exact size and SHA-256, atomically replaces the current AppImage and restarts. The release also embeds Gear Lever/AppImageUpdate update information (`gh-releases-zsync`) and publishes `Lemrinux-v<version>-Linux.AppImage.zsync`. |
| Portable tarball | Any other executable, including an extracted release tarball | Downloads the release `.tar.gz`, verifies size and SHA-256, rejects unsafe archive members, extracts under `$XDG_DATA_HOME/Lemrinux-Next/updates/installed-…` and starts the new binary after exit. |
| Debian package | Executable is `/usr/lib/lemrinux/Lemrinux` | Confirms the release has a `.deb` asset, then runs `pkexec /usr/lib/lemrinux/lemrinux-apt-update <Debian package version>`. The helper updates APT from the signed Lemrinux repository, installs the exact package version for the channel, verifies `dpkg-query` reports that version, and Lemrinux restarts after exit. |

The release asset names are:

- `Lemrinux-v<version>-Linux.AppImage`
- `Lemrinux-v<version>-Linux.AppImage.zsync`
- `Lemrinux-v<version>-Linux.deb`
- `Lemrinux-v<version>-Linux.tar.gz`
- `Lemrinux-v<version>-SHA256SUMS`

Every GitHub Release must attach all three packages, the AppImage's `.zsync`
metadata and the checksum file. The `.deb` asset is what tells Debian builds
that the release is complete and installable through APT. The AppImage embeds
`gh-releases-zsync|yaya0631|lemrinux|latest|Lemrinux-*-Linux.AppImage.zsync`
using `appimagetool -u`, so Gear Lever and AppImageUpdate discover new releases
and the `.zsync` asset enables delta updates.

`scripts/fetch-appimagetool.sh` downloads and verifies the pinned official
`appimagetool` 1.9.1 asset. `scripts/build-appimage.sh` requires `zsyncmake`
(Ubuntu package `zsync`) to generate the `.zsync` file, validates the embedded
update information and `.zsync` metadata, and fails if either is missing.
The release workflow installs `zsync`, fetches the pinned tool, runs the build
and verifies the embedded update information before uploading assets.

AppImages from the final v2.6.1 build onward embed this update information;
the v2.6.0 AppImage and the initial v2.6.1 build published before `ce0090f`
did not, so Gear Lever/AppImageUpdate installations of those builds require a
one-time manual install of a newer AppImage before automatic updates work.
Never move or reuse a published release tag or replace its assets after
publication: publish any post-release fix as a new version and tag so update
clients see a new release consistently.

## Debian package and signed APT repository

- Repository URL: `https://yaya0631.github.io/lemrinux/apt`
- Suites: `stable` (final releases) and `beta` (prereleases). The `beta`
  `Release` carries `NotAutomatic: yes` and `ButAutomaticUpgrades: yes` so a
  normal stable APT upgrade does not silently switch channels. The in-app
  helper selects `stable` or `beta` and pins `lemrinux=<exact version>` with
  `--allow-downgrades`, which also makes channel switches explicit.
- Package files live in `pool/main/l/lemrinux/` on the `gh-pages` branch and
  are retained across releases so older versions and channel switches remain
  installable.
- The package installs:
  - `/etc/apt/sources.list.d/lemrinux.sources` (deb822 source, shipped as a
    conffile),
  - `/usr/share/keyrings/lemrinux-archive-keyring.gpg` (public signing key),
  - `/usr/lib/lemrinux/lemrinux-apt-update` (fixed root helper).
- `InRelease` (clearsigned) and `Release.gpg` (detached) sign the indexes with
  the archive signing key. `scripts/build-apt-repo.sh` rebuilds both suites
  from every `.deb` in `pool/` and verifies each `InRelease` with `gpgv`.
- The public key fingerprint is committed in `packaging/apt/fingerprint.txt`
  and the public keyring in `packaging/apt/lemrinux-archive-keyring.gpg`.
  The private key is never committed.

### Public landing page and one-command installer

GitHub Pages serves the Lemrinux site from the `gh-pages` branch root:

- `/` — public landing page (`packaging/pages/index.html`) with the install
  command, supported systems and links to releases/source.
- `/install.sh` — official installer (`scripts/install.sh`).
- `/apt/` — signed APT repository and `index.html` instructions.

`scripts/build-site.sh <site-root>` runs `scripts/build-apt-repo.sh` and
publishes the landing page and installer into the same `gh-pages` checkout.
The installer:

1. requires root and checks for Ubuntu 24.04 / Linux Mint 22.x (`noble`)
   amd64; other systems are directed to the AppImage/tarball releases,
2. installs missing `curl`, `gnupg` or `ca-certificates` prerequisites,
3. downloads `lemrinux-archive-keyring.gpg` over HTTPS and verifies its
   fingerprint against the hard-coded current fingerprint,
4. writes `/usr/share/keyrings/lemrinux-archive-keyring.gpg` and the same
   `/etc/apt/sources.list.d/lemrinux.sources` shipped by the `.deb`,
5. runs `apt-get update` and installs `lemrinux`.

It is idempotent and supports `--dry-run` (verifies the key and prints the
planned actions without changing the system) and `--help`. The metadata check
enforces that the installer fingerprint, repository URL, paths, embedded APT
source and landing-page install command stay in sync with the repository.

### APT key generation and rotation

The current archive signing key is an RSA-4096 signing key valid until
2031-12-25. To rotate it:

1. Generate a new key in a clean GnuPG home:
   ```sh
   GNUPGHOME=$(mktemp -d)
   export GNUPGHOME
   gpg --batch --pinentry-mode loopback --passphrase '' --quick-generate-key \
     "Lemrinux APT Repository Signing Key <matoub3100@gmail.com>" rsa4096 sign 5y
   FPR=$(gpg --batch --with-colons --list-secret-keys \
     "Lemrinux APT Repository Signing Key" | awk -F: '$1=="fpr"{print $10; exit}')
   gpg --batch --export "$FPR" > packaging/apt/lemrinux-archive-keyring.gpg
   printf '%s\n' "$FPR" > packaging/apt/fingerprint.txt
   gpg --batch --armor --export-secret-keys "$FPR" > /secure/path/apt-signing-key.asc
   ```
2. Store the private key as the GitHub Actions secret `APT_GPG_PRIVATE_KEY`
   (and `APT_GPG_PASSPHRASE` only if the key is passphrase-protected).
3. Build and publish a Lemrinux release so the new keyring ships in the `.deb`
   and the repository is re-signed with the matching key.
4. Verify with `gpg --show-keys --with-colons packaging/apt/lemrinux-archive-keyring.gpg`
   and `bash scripts/check-release-metadata.sh`.

## GitHub repository setup (one time)

1. Make the repository public; the unauthenticated GitHub API and
   unauthenticated APT/Pages endpoints must be readable.
2. Set the Actions secret `APT_GPG_PRIVATE_KEY` to the armored private signing
   key (and `APT_GPG_PASSPHRASE` if protected):
   ```sh
   gh secret set APT_GPG_PRIVATE_KEY < /secure/path/apt-signing-key.asc
   ```
3. Enable GitHub Pages from the `gh-pages` branch root:
   ```sh
   gh api -X POST repos/yaya0631/lemrinux/pages \
     -f 'source[branch]=gh-pages' -f 'source[path]=/'
   ```
   The first release workflow run creates the `gh-pages` branch and publishes
   the public landing page, `/install.sh` and the signed repository under
   `/apt/`.
4. Confirm the Pages URL serves `https://yaya0631.github.io/lemrinux/`,
   `https://yaya0631.github.io/lemrinux/install.sh`,
   `https://yaya0631.github.io/lemrinux/apt/dists/stable/InRelease` and
   `https://yaya0631.github.io/lemrinux/apt/dists/beta/InRelease`.

## Release procedure

1. Choose the next SemVer version (patch for fixes, minor for features such as
   this release, prerelease suffix for beta).
2. Update the workspace `version` in `Cargo.toml` (all crates inherit it) and
   `Cargo.lock` via Cargo.
3. Add the newest Debian entry at the top of `packaging/debian/changelog`:
   `lemrinux (<Debian version>-1) unstable; urgency=medium` with the date and
   signed maintainer line. Prereleases map `-beta.1` to `~beta.1` and replace
   further hyphens in prerelease identifiers with dots.
4. Add a matching `## <version> (<release date>)` section to `CHANGELOG.md`
   with Added/Changed/Fixed/Verification information. This section becomes the
   GitHub Release body.
5. Update user documentation and privacy policy whenever network/update
   behavior changes, and update translations for any UI text changes
   (`python3 LemrinuxDev/tooling/dev/extract_texts.py`).
6. Run the full checks:
   ```sh
   bash scripts/fetch-platform-tools.sh
   bash scripts/check-release-metadata.sh
   cargo test --workspace
   bash scripts/build-deb.sh
   bash scripts/build-appimage.sh
   bash scripts/build-tarball.sh
   ```
7. Commit with a clear message, tag `v<version>`, and push the commit and tag
   to the public repository:
   ```sh
   git tag -a v<version> -m "Lemrinux <version>"
   git push origin main v<version>
   ```
8. The `Release packages and APT repository` workflow fetches the pinned
   official Android platform-tools and `appimagetool`, builds and verifies all
   assets (including the signed/updateable AppImage, `.AppImage.zsync`,
   `.deb` and `.tar.gz`), creates the GitHub Release with every asset, and
   publishes the landing page, installer and signed APT repository to
   `gh-pages` through `scripts/build-site.sh`. Check the workflow log and the
   public release/Pages URLs, including the `.AppImage.zsync` release asset
   and `https://yaya0631.github.io/lemrinux/install.sh`.
9. Install the new `.deb` or AppImage on a clean XDG home and exercise the
   update card (source/AppImage/tarball/Debian as applicable) before
   announcing the release.

## Checklist for every future modification

Any change that ships to users must keep the update pipeline professional:

- [ ] Version bump in `Cargo.toml` and `Cargo.lock`.
- [ ] Matching `packaging/debian/changelog` entry (with Debian prerelease
      mapping if applicable).
- [ ] Matching `CHANGELOG.md` release notes; user-facing update notes are part
      of the release, not an afterthought.
- [ ] Release asset compatibility preserved: AppImage `.AppImage` with embedded
      update information and matching `.AppImage.zsync` asset, Debian `.deb`,
      tarball `.tar.gz`; asset names/URLs trusted only from this repo.
- [ ] SHA-256/size verification still required for downloads; `InRelease`
      signing and package keyring kept in sync; APT helper still pins the
      exact package version and keeps stable/beta channel semantics.
- [ ] UI texts and translations updated; privacy policy updated for any new
      network endpoint or data flow.
- [ ] Public landing page and one-command installer kept in sync with the APT
      repository URL, keyring path, fingerprint and source-list content;
      `scripts/build-site.sh` and `gh-pages` publication remain green.
- [ ] `scripts/check-release-metadata.sh`, `cargo test --workspace`, package
      builds and self-checks pass.
- [ ] GPL-3.0-only license and third-party notices preserved.
- [ ] Release tag pushed from `main`; CI release/APT workflow green; public
      endpoints verified after publication.
