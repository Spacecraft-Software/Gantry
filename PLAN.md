# Gantry — Plan

MVP: M0–M3 — Gantry v1.0

## M0 — v0 scaffold

- [x] P-001 greetd IPC worker thread with mock backend
- [x] P-002 Session discovery (XDG) and user picker (passwd)
- [x] P-003 Login state machine with remember-last
- [x] P-004 Theme registry and §11.6 two-stage resolution
- [x] P-005 Linux VT palette programming and restore
- [x] P-006 Banner art with variants and VT-safe glyph check
- [x] P-007 Background effects: starfield, fire, matrix, plasma
- [x] P-008 Banner effects: typewriter, beams
- [x] P-009 Idle screensaver with block clock
- [x] P-010 Fingerprint prompt classification and scanner widget
- [x] P-011 Type-ahead password during a scan
- [x] P-012 Remappable CUA and Vim key bindings
- [x] P-013 Accessible linear mode and JSON subcommands
- [x] P-014 NixOS module (VT and kiosk modes, fprintd PAM args)

## M1 — Validation on Bravais

- [x] P-015 Run on a real VT: palette, glyphs, Caps Lock LED
- [ ] P-016 Fingerprint flow on the T490s sensor
- [ ] P-017 Kiosk mode under niri + Alacritty
- [ ] P-018 Speakup read-through of accessible mode (§18.4)
- [x] P-019 Measure frame cost and idle CPU; set §22 budgets (README, Budgets)

## M2 — Polish

- [x] P-020 Settle open questions in the PRD
- [ ] P-021 Fairing hand-off (no blank flash between splash and login): Gantry sets its palette before the first clear; Fairing paints greetd's console with the canvas at the handoff (Fairing PR #11, FRN-SRS-106); open until checked on the T490s
- [ ] P-022 Texinfo manual `doc/gantry.texi` (§8)
- [ ] ~~P-023 Upstream greetd patch to cancel during a scan~~ (dropped)
- [ ] P-024 Concurrent fingerprint-or-password Rust PAM module
- [ ] P-029 Nickel config and themes evaluated at runtime, with contracts
- [x] P-031 Katakana Matrix rain on the Linux console (patched console font, restored on exit)
- [x] P-032 Login-screen clock with the UTC offset (tuigreet parity)
- [x] P-037 `saver run`: the screensaver on its own for desktop idle hooks and screen lockers, waking on keys, clicks and mouse moves
- [x] P-036 Steelbore OS branding: logo banner on Steelbore OS, name on short screens, `brand` setting
- [ ] P-030 `gnt` command alias and registry entry
- [x] P-033 CLI Standard surface: noun-verb, envelope, structured errors, `schema`, `describe`, `SKILL.md`
- [x] P-034 Terminal protocols: kitty keyboard, OSC 9;4 progress, gate, probe, restore, overrides
- [x] P-035 Accessibility audit: GTK hint parse, reserved screen-reader chords

## M3 — Release

- [ ] P-025 `packaging/guix.scm` and `packaging/PKGBUILD` (§5.5)
- [ ] P-026 CI: fmt, clippy, tests, `cargo audit`, `cargo deny`, `reuse lint`
- [ ] P-027 SBOM and release manifest (§24, §25)
- [ ] P-028 `CHANGELOG.md` and tagged signed release
