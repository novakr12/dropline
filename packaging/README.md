# Distribution Packaging

Packaging definitions for **Dropline** (`dropline`):

- **Debian / Ubuntu (`.deb`)**: [`packaging/deb/build-deb.sh`](deb/build-deb.sh)
- **Linux Binary Tarball (`.tar.gz`)**: [`packaging/linux/build-tarball.sh`](linux/build-tarball.sh)
- **Systemd User Services**: [`packaging/linux/dropline.service`](linux/dropline.service) (desktop) and [`packaging/linux/dropline-headless.service`](linux/dropline-headless.service) (headless)
- **Fedora COPR (`.spec` + SRPM)**: [`packaging/rpm/`](rpm/) and [`.copr/Makefile`](../.copr/Makefile)
- **Arch AUR (`PKGBUILD` + `.SRCINFO`)**: [`packaging/aur/`](aur/)
- **Windows Installer (Inno Setup 6)**: [`packaging/windows/dropline.iss`](windows/dropline.iss)

---

## 1. Debian / Ubuntu (`.deb`) & Linux Tarball

Release workflows automatically attach `dropline_<version>_amd64.deb` and `dropline-<version>-x86_64-linux.tar.gz` to GitHub Releases.

Build locally after `cargo build --release --locked`:

```bash
bash packaging/deb/build-deb.sh 0.1.0 target/release dist/linux
bash packaging/linux/build-tarball.sh 0.1.0 target/release dist/linux
```

## 2. Systemd User Services (Optional)

Packages install two user units under `/usr/lib/systemd/user/`:

- **Desktop session** (starts in the system tray when you sign in):

  ```bash
  systemctl --user enable --now dropline.service
  ```

- **Headless machine without a desktop** (runs the daemon without waiting for a graphical session):

  ```bash
  systemctl --user enable --now dropline-headless.service
  ```

  To start the headless service automatically at boot without an interactive login, also enable lingering for your user:

  ```bash
  loginctl enable-linger "$USER"
  ```

## 3. Fedora COPR

COPR builds directly from this repository using [`.copr/Makefile`](../.copr/Makefile) (`make_srpm`), which vendors Cargo dependencies into a temporary `cargo-vendor/` archive.

### One-time COPR setup

1. Create a project on <https://copr.fedorainfracloud.org> (for example `novakr12/dropline`) targeting your Fedora releases.
2. Add package **`dropline`** with **Source Type: SCM**:
   - Clone URL: `https://github.com/novakr12/dropline`
   - Spec File: `packaging/rpm/dropline.spec`
   - SRPM Build Method: **make_srpm**
3. To auto-trigger COPR rebuilds from GitHub Actions on release tags:
   - Add GitHub repo secret `COPR_CONFIG` with the contents of `~/.config/copr`.
   - Add GitHub repo variable `COPR_PROJECT` = `<username>/dropline`.

Users install with:

```bash
sudo dnf copr enable novakr12/dropline
sudo dnf install dropline
```

### Local SRPM smoke test

```bash
mkdir -p /tmp/dropline-srpms
bash packaging/rpm/build-srpm.sh packaging/rpm/dropline.spec /tmp/dropline-srpms
```

## 4. Arch Linux (AUR)

### One-time AUR setup

1. Add an SSH key on <https://aur.archlinux.org>.
2. Push the initial package files:

   ```bash
   git clone ssh://aur@aur.archlinux.org/dropline.git /tmp/aur-dropline
   cp packaging/aur/dropline/PKGBUILD packaging/aur/dropline/.SRCINFO /tmp/aur-dropline/
   (cd /tmp/aur-dropline && git add PKGBUILD .SRCINFO && git commit -m "Initial import: dropline 0.1.0" && git push)
   ```

3. To auto-push updates on GitHub Releases:
   - Add GitHub repo secret `AUR_SSH_PRIVATE_KEY`.
   - Add GitHub repo variable `AUR_PUBLISH` = `true`.

Update locally without pushing:

```bash
bash packaging/aur/update-aur.sh 0.1.0
```

## 5. Windows

On Windows release tags, GitHub Actions builds `dropline.exe`, packages `dropline-<version>-x86_64-portable.zip`, and compiles `packaging/windows/dropline.iss` with Inno Setup 6 into `dropline-<version>-x86_64-setup.exe`.
