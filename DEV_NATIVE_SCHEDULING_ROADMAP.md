# DEV roadmap: Muse, native scheduling and selected fork improvements

Base: fork-0.22.1-r3 (424c9adb). Stable main and updater assets are not replaced
by this development branch. Owner has authorized manual, one-off native WhatsApp
scheduling in this fork; no local scheduled sending, bulk messages, automated
replies or external API. Do not copy upstream dependency implementations.

## Development work

- Muse: extract known textual primitives from unifiedResponse; retain legacy
  response support, reject unknown/HTML/action payloads, and selectively recover
  unedited placeholders from their retained protobuf. An edited placeholder
  without the latest original is not recoverable safely from old raw data.
- Native schedule: text-only composer dialog, local date/time, quick choices,
  saved per-account custom offset, account-scoped encrypted recovery record,
  native prepare/publish/unschedule, server post status and explicit cancellation.
  Never re-send an uncertain publication automatically.
- Protocol pin: 29ac459e06cabb8f50ae2f947e510b8f3d69c63a, exactly four
  commits beyond 8d17998, including #2250 and #2253 cancellation/ACK repairs.
  The compared SDK revisions contain no Cargo manifest/lockfile changes.
  Cargo.toml and the Git source entries of Cargo.lock were advanced together;
  cargo check --locked is still required. #2361 is not imported.
- Second review completed in code: mixed Muse responses, bounded historical
  recovery in 16-row pages, tolerant JSON decoding, schedule rendering
  without full-list copies (40 rows per page), dialog/worker failure handling,
  elapsed delivery indicators, PN/LID mapping and original group author,
  local settlement retry via the existing worker tick, duplicate cancellation
  prevention, non-success post reconciliation, and active/terminal separation.
- Initial conditional-reveal reception: account-encrypted inbox and release
  tables, matching of reveal ID/chat/time, out-of-order arrival, restart
  recovery, SDK-authenticated opening only after server release and due time,
  cancellation tombstones, alias mapping, and key/ciphertext removal after
  processing. Live MESSAGE_UNSCHEDULE from another own device reconciles
  existing outgoing records. Normal chat notifications use the archive path,
  not protocol actions from the opened body.
- The incoming SQL predicates were exercised separately with synthetic SQLite
  fixtures for both arrival orders, future time, mismatched chat/timestamp,
  cancellation, duplicate consumed key and invalid key size. This is not a
  Rust compilation, full unit test run, or WhatsApp live verification.

## Review commits (15 Dec 2026)

- 0f8ed5f: mixed replies, schedule state and dialog recovery.
- ea04851: SDK pin and schedule UI borrow fix.
- b230777: no repeated uncertain cancellation.
- dddf94c: bounded Muse recovery and schema compatibility.
- 1d833dc: original group author and local settlement retry.
- a592858: incoming encrypted envelopes and authorized reveal.
- 1860790: recover persistent local writes during the session, protect
  cancellation barriers across aliases.

## Remaining blockers

- Windows cargo check --locked --tests passed twice. All 31 focused
  library tests passed. After extending the attachment menu regression
  test to click all seven entries, cargo test --locked --all-targets
  passed: 2938 passed, 0 failed, 23 ignored. The local debug executable
  was built successfully. All-features checks, Clippy, documentation
  checks and live multi-device verification remain separate gates.
- Own-device history, phone-created schedules, post notices and cancellation
  history are implemented. Verify actual delivery with real protocol events.
- Validate recovery after a crash during a failed SQLite settlement and
  bounded tombstone retention. Terminal outgoing crypto payload cleanup
  and direct local-time conversion are implemented.
- Muse edited bodies now have an authoritative recovery path. Older edits
  without preserved bodies need history resync. Task notifications and
  additional structured content still require verified schema evidence.
- Do not merge main, publish releases, access private chat archives or run a
  live-account send without explicit validation and consent.

## Gate before any release

1. On the Windows laptop, create a separate worktree of dev/muse-native-scheduling,
   use the repository's toolchain and CI_RESOURCE_POLICY.md, and run formatting,
   cargo check --locked, focused tests (bot_replies, bot_backfill, scheduling,
   archive::scheduled, schedule_confirmation), then the AGENTS.md full suite.
2. Run the synthetic demo and inspect both themes, narrow windows, keyboard
   focus, Windows stale-caret regression, scroll and voice STT (Groq/Gemini).
   Do not add a DEV binary to main or let it replace the r3 install.
3. Link a separate test account or use an explicit consenting test chat. Compare
   real Muse responses, edits, Unicode, links and historical recovery against
   the phone; never export the archive or log private content.
4. Schedule one test text sufficiently far in the future, verify a positive
   server acknowledgement and the phone's scheduled list, restart ZapFast,
   test actual delivery with ZapFast closed, and test a separate cancellation.
   Verify recipient visibility and time zone. Unknown ACKs must remain unknown.
5. Validate live conditional reveal/cancellation, own-device history, phone-
   created schedules, post receipts after offline periods and canonical JID
   reconciliation. Do not declare complete cross-device support until tested.
   Validate group cancellation after checking the newer SDK fixes.
6. Only after regression and real-account tests, consider a new stable build.

## Next selected improvements (not yet implemented)

Source projects inspected: ZapFast Plus v0.27.0 (Lucas Apolinario; older egui,
fastframe and whatsapp-rust pins), vitorbrex/zapfast redesign, and
MasterStreet423/zapfast-omarchy.

- Local message reminders: explicit right-click, preset and custom time,
  native desktop notification, per-account encrypted storage, no outgoing send.
  Reference Plus src/gb.rs and src/ui/gb.rs.
- Audio stickers: adapt the existing upstream audio badge/media playback path;
  keep ordinary sticker behavior, test play/pause and cache lifetime.
- Quick replies: manual user-chosen text snippets, never automatic sending.
  Reference Plus quick_reply expansion with clear preview.
- Translation: user-triggered, provider explicitly selected; disclose data
  transmission and do not send private text to an external provider silently.
- Redesign: selectively port pinned-panel usability, copy-selected-text,
  waveform scrubbing and menu polish; preserve our focus fixes and STT.
- Quick notification replies: adapt Omarchy's separate notification-reply
  design to Windows, preserving account, lock and chat privacy.
- Native scheduling enhancements after core validation: phone-created items,
  incoming reveals, media, safe rescheduling (cancel confirmed before publishing
  a replacement), cross-device reconciliation, global manager with lock-aware
  filtering and configurable quick times.

References:
- https://github.com/oxidezap/whatsapp-rust/pull/2196
- https://github.com/oxidezap/whatsapp-rust/pull/2204
- https://github.com/crmne/zapfast/issues/948
- https://github.com/crmne/zapfast/issues/1302
- https://github.com/lucasapolinarioo/zapfast-plus
- https://github.com/vitorbrex/zapfast/tree/redesign
- https://github.com/MasterStreet423/zapfast-omarchy

## Local Windows implementation pass (15 Dec 2026)

- Separate local DEV worktree; stable checkout and installed executable untouched.
- Imported own-device native schedules from live metadata and history; the sender's key only opens the private schedule preview, never authorizes chat delivery.
- Applied history cancellations before snapshots. Durable server post notes handle out-of-order confirmation; successful publication can file the original own-device message locally at its due time, without a second network send.
- Authenticated release keys may recover after a corrupt key; consumed/cancelled barriers remain. Terminal crypto payloads are cleared after consumption or a seven-day grace for definitive cancellation/rejection; uncertain schedules and history remain.
- Replaced the minute-by-minute local-time scan with Jiff's direct ambiguity-aware conversion (DST gaps/folds rejected).
- Muse migration v3 retains only authoritative unreadable edited bot bodies separately from the original message payload; conditional reclassification preserves edited/revoked state and refuses stale bytes. Existing older edits whose latest body was never stored require history resync.
- Added Rust regression fixtures using actual SDK-sealed test messages, archive persistence, out-of-order post/cancellation, payload retention and edited bot recovery.
- Local verification: all five SQLite smoke-test groups passed using exact SQL extracted from source against synthetic in-memory tables; rustfmt completed and git diff --check passed. Windows cargo check --locked --tests passed with pinned Rust 1.98.0 (cold check 15m 44s; final source commit recheck 4.63s). No real account data accessed, no live messages sent. The default all-targets Rust test suite and debug build subsequently passed (2938 tests passed, zero failed, 23 ignored). Live multi-device behavior and the remaining all-features and static checks still require confirmation.

## Production hardening review (15 Dec 2026)

- Refactored the authoritative Muse backfill row and grouped schedule settlement transition parameters; removed redundant conversions. Formatting and strict Clippy (default and all features) pass on Windows.
- Network publication and cancellation require a committed recovery record. Only those writes temporarily use SQLite FULL synchronization; nested uncommitted batches are refused. Crash/reopen regression tests preserve uncertain outcomes without resending.
- Terminal schedule history deletion keeps opaque consumed IDs and discards associated pending envelopes/notes; historical snapshots cannot revive deleted terminal schedules. Indexed pending release/post queries. New encrypted-archive migration regression reopens old schema twice and preserves existing message rows.
- Corrected VFR H.264 animation playback: a single normal-rate MP4 edit's presentation duration supersedes padded media-header duration. The existing FFmpeg regression passes unchanged on FFmpeg 8.1.1.
- Windows default all-targets suite: 2941 passed, 0 failed, 23 ignored. The 17 focused scheduling tests passed. Repository policy checks passed (13 policy tests). The full all-features test execution is a separate gate.
- OSV batch query on the public Cargo.lock: 834 registry package versions and 7 Git pins, 16 advisory matches. Six informational unmaintained notices, nine heapless 0.7.17 issues, one rustix 1.1.4 issue. No direct Git-pin matches; this does not establish that the Git dependencies are safe. heapless is present on Windows through phonenumber -> postcard default features, whose phone metadata use is ordinary serialization/deserialization; reachable vulnerable collection operations have not been established. Current stable phonenumber and postcard do not provide a compatible heapless upgrade. rustix 1.1.6 is available; runtime Windows normal/build dependency tree does not contain rustix 1.1.4. Review the narrow compatible update for supported non-Windows platforms and retest. Dependabot alerts are disabled; no repository settings were changed.
- Local parallel-install dev-profile modifications remain outside the product commit. No real chat data inspected, messages sent, stable executable changed, main merged, or release published. Validate live protocol behavior, exact production build, updater/rollback, cross-platform coverage, and residual dependency risk before promotion.

## Release candidate safety pass (15 Dec 2026)

- Narrow lockfile upgrade from rustix 1.1.4 to 1.1.6 for RUSTSEC-2026-0486. Cargo metadata --locked accepts the full lockfile. Preserved all unrelated package resolutions; rustix's own windows-sys edge uses the resolver-generated version. Non-Windows runtime coverage remains necessary.
- The separate local dev-profile is not part of the production commit. Two all-features failures in that local variant exercise intentionally disabled updater/legacy IPC behavior; run the canonical all-features suite without the private isolation feature.
- Fork updates require an exact release tag and an exact version banner from the compiled executable. No silent upstream branch-tip fallback, and no success notification if the running version is different.
- Windows replacement uses a SHA-256-verified staged executable, a unique preserved backup, File.Replace, an exit check on the previous process, and rollback on a detected immediate startup failure. The helper leaves its failure log and does not automatically relaunch the old executable after rollback. Build stdout no longer risks filling an undrained pipe.
- Stand-in executable integration fixtures cover successful replacement, immediate startup failure and incorrect candidate checksum. A separate local fixture also verifies backup collisions, locked target rejection, and byte-for-byte rollback. The installed stable binary was copied and hash-verified on the test PC without changing the app or inspecting its data.
- The Windows executable rollback test is not a full account/database restoration test. Before replacing a real installation, stop both app instances, preserve the existing profile and its keyring relationship, and validate the release build and updater path. No production installation or release tag changed.
