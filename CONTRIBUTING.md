# Contributing to Hidra

Thanks for helping. Hidra is a small project with one maintainer, so please keep changes small and clear.

By taking part you agree to the [Code of Conduct](CODE_OF_CONDUCT.md).

## Ways to help

- **Report a bug.** Use the [bug form](https://github.com/GiorgioMedico/hidra/issues/new/choose). Search first.
- **Ask for a device.** Use the device form. A real device to test on is the most useful thing you can offer.
- **Translate.** See [Translations](#translations).
- **Fix something or build a feature.** Read on.

Security problems: do not open an issue. See [SECURITY.md](SECURITY.md).

## Before you start

- Small fixes (typos, a clear bug) can go straight to a pull request.
- For anything bigger, open an issue first and wait for a reply. This saves you from work that may not be merged.
- Look for issues labelled `good first issue` or `help wanted`.

## Set up and build

You need Rust 1.88 or newer. On Debian or Ubuntu:

```
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev
git clone https://github.com/GiorgioMedico/hidra.git
cd hidra
cargo build
```

To run the service and the app, follow [docs/service.md](docs/service.md).

## Checks

A pull request must pass the same checks as CI:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
```

The code must also build on Rust 1.88, and must not use GTK newer than 4.12 or libadwaita newer than 1.5. The automatic tests never need a device. CI also looks for known vulnerabilities in the libraries.

## Rules for the code

- Users must never need to edit a config file or type a command. A new feature that users can see needs its interface in the app.
- A change that writes to a device must say which real device you tested it on.
- Every text the user sees goes through the translation functions in `crates/hidra-config/src/lang.rs`, never a bare string.
- Keep the `hidpp` crate free of GTK, D-Bus and configuration code.

## Adding a device

A device is one descriptor file, `devices/<name>/device.toml`, plus a picture. Copy [the MX Master 3S](devices/mx-master-3s/device.toml); its comments explain each field. The model name must match the name the device reports.

Test on the real hardware and say in the pull request what you tried: that the device is found, DPI, scroll wheel settings, every button you list, and battery. Say what did not work.

## Translations

The app has Italian, Spanish, French and German catalogues. Each language is one file in `crates/hidra-config/lang/`, with the English text on the left and the translation on the right. To fix a translation, edit that file. To add a language, add a file and one line in `lang.rs`.

All catalogues must stay complete. When you add or change a user-facing text, update every catalogue. `cargo test` fails if one is missing or out of date.

## Pull requests

- One pull request, one thing. Smaller is better. Finish one before you open the next.
- The title follows the [commit format](#commits).
- Link the issue. Fill in the template.
- Add or update tests when you change behaviour.
- Add a screenshot for interface changes.
- Be ready to change things after review. Reviews are done by one person, in spare time.

## Commits

One line, no body, no trailers: `type: short description`.

- `type` is one of `feat`, `fix`, `refactor`, `docs`, `test`, `style`, `chore`, `perf`, `ci`.
- The description is 1 to 5 words. No scope.

Example: `fix: thumb wheel direction`.

## Not accepted

- Logitech logos, images, renders, firmware or decompiled code, or text copied from Logitech software. Hidra is not affiliated with Logitech.
- Code from other projects, such as Solaar or logiops, unless the licence allows it and you credit it.
- Features that need root access or the vendor's software.
- Large changes that nobody discussed first.
- Changes that only restyle or move code.

## Licence and AI tools

Hidra is GPL-3.0-or-later. Your contribution is released under the same licence. You keep your copyright. There is no CLA.

You may use AI tools if you understand, test and answer for what you send. Write issues and replies yourself.
