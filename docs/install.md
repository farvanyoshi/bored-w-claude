# Installing cellsurf

Linux (x86-64, arm64; glibc 2.35 or newer, such as Ubuntu 22.04 or Debian 12)
and macOS (Apple silicon, Intel):

```sh
curl -fsSL https://github.com/farvanyoshi/bored-w-claude/releases/latest/download/install.sh | sh
```

While the repository is private, use the [GitHub CLI](https://cli.github.com),
signed in with `gh auth login` to an account that can read it:

```sh
gh release download -R farvanyoshi/bored-w-claude -p install.sh -O - | sh
```

The program goes to `~/.local/bin/cellsurf`, after its SHA-256 is checked
against the release's `SHA256SUMS`. The script says if that directory is not
on your `PATH`.

| Variable | Meaning | Default |
|---|---|---|
| `CELLSURF_VERSION` | release tag to install, e.g. `v0.1.0` | latest |
| `CELLSURF_INSTALL_DIR` | where the program goes | `~/.local/bin` |

Set them on `sh`: `... | CELLSURF_VERSION=v0.1.0 sh`.

Run the same command again to upgrade. To uninstall, delete
`~/.local/bin/cellsurf` and `~/.cellsurf` (settings, cookies, Chromium).

Chromium is not in the download: cellsurf fetches it (135 to 431 MB) the first
time it needs it, or when you run `cellsurf --install-chromium`, checks its
SHA-256 and puts it in `~/.cellsurf/chromium`. If Linux libraries it needs are
missing, cellsurf prints the command that installs them.

Chromium confines web pages in a sandbox. Ubuntu 23.10 and later let only
programs they know make one, so there `cellsurf --engine cef` first prints a
command to run once. Until then, and as root, plain `cellsurf` uses the native
engine.

`cellsurf --engine native` works without it. It draws text with the system's
fonts; if a minimal Linux system has none, install some (Debian and Ubuntu:
`apt install fonts-dejavu-core fonts-liberation`).

## Making a release

1. Set `version` under `[workspace.package]` in `Cargo.toml`, run
   `cargo build` to update `Cargo.lock`, and merge.
2. Tag that commit and push the tag: `git tag v0.1.0 && git push origin v0.1.0`.

`.github/workflows/release.yml` builds the four archives, tests `install.sh`
against each on its own platform, and publishes the release. To try it without
publishing, run the workflow by hand (Actions, Release, Run workflow).

`SHA256SUMS` catches damaged or swapped downloads, not a compromised GitHub
account: it comes from the same release.
