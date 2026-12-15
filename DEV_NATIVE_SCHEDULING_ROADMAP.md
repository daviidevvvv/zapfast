# DEV roadmap: Muse, native scheduling and selected fork improvements

Base: fork-0.22.1-r3 (424c9adb). Stable main and updater assets are not replaced
by this development branch. Owner has authorized manual, one-off native WhatsApp
scheduling in this fork; no local scheduled sending, bulk messages, automated
replies or external API. Do not copy upstream dependency implementations.

## Current development work (uncompiled)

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

- The Windows laptop appeared online but Desktop Commander did not answer
  the terminal request. No Rust build or test suite has run.
- Own-device history and phone-created schedules still need dedicated
  integration; history classification deliberately hides sealed bodies
  rather than showing them before authorization. Live receive/cancel is
  implemented but must be tested with actual protocol events.
- Verify sender-side chat display after a server post, cancellation replay
  across history, recovery after a crash during a failed SQLite settlement,
  terminal outgoing key/payload retention and bounded tombstone cleanup.
- Muse edited history, task notifications and additional structured content
  require verified schema evidence; never recover stale edits or execute bot
  actions. Local-time direct conversion and server-specific window remain.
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
5. Validate live conditional reveal/cancellation and out-of-order notices;
   implement own-device history and complete phone-created schedule import,
   post receipts after offline periods, and canonical JID reconciliation. Do not declare complete cross-device support until
   tested. Validate group cancellation after checking the newer SDK fixes.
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
- Local verification: all five SQLite smoke-test groups passed using exact SQL extracted from source against synthetic in-memory tables; rustfmt completed and git diff --check passed. Windows cargo check --locked --tests started with pinned Rust 1.98.0. No real account data accessed, no live messages sent. Full Rust build/tests and live multi-device behavior still require confirmation.
