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
- Protocol pin: 8d17998 in whatsapp-rust already includes #2196 and #2204.
  Later cancellation/phash fixes (#2250, #2253, #2361) must be evaluated before
  a stable release; no dependency bump is made yet.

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
5. Implement/reconcile own-device history and incoming conditional reveal,
   out-of-order notifications, post receipts after offline periods, and
   canonical JID aliases. Do not declare complete cross-device support until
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
