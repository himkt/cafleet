# Deliver multipart PTY notifications and verify native permission requests

**Status**: Complete
**Progress**: 10/10 tasks complete
**Last Updated**: 2026-12-20

## Overview

Deliver each broker message as an ordered sequence of bounded notifications, resuming short PTY writes without repeating accepted bytes. Trace native permission requests from the Member's PTY through durable storage and the Director's editor so a delivery stall can be distinguished from a missed prompt.

## Background

In [#749](https://github.com/himkt/cafleet/issues/749), macOS accepted 1,022 of 1,185 bytes on a Codex Director's PTY. The disarmed draft held 57 later messages. Capacity varies, and even a 512-character notification can exceed that byte count.

In [#750](https://github.com/himkt/cafleet/issues/750), Claude Code displayed a Bash approval menu on tmux and herdr. The [design 274 probes](../0000274-backend-behavior/design-doc.md#live-checks-on-2026-12-19) polled `member_runtime_events` directly for a new `interaction_opened` on the target run for 12 seconds. Both timed out. A stalled preview alone cannot explain that observation. The first failing stage remains unknown.

## Success Criteria

- [x] On both recipient roles each rendered notification fits the live editor and contains at most 512 Unicode scalars. Concatenating the numbered payloads reproduces the entire display text. One message ID retrieves the exact original.
- [x] The macOS reproduction and injected short writes deliver exact framed bytes, one guarded submission per complete part and then the queued follow-up. Interrupted delivery never replays an accepted prefix or automatically submits a partial write.
- [x] A stable supported permission form opens one actionable interaction on each multiplexer. Redraws preserve identity, a repeat after closure gets a new identity, and ambiguous forms admit zero automatic answer bytes.
- [x] A held Director inbox leaves a live request independently inspectable. Separate allow and deny runs establish the native tool result, operation-specific effect, closure and resumption of queued input for each supported form.

---

## Specification

### Plan the entire message before typing

Use the same planner in `src/runtime/preview.rs` for Director and Member inboxes, including self-sends and runtime event JSON. Keep one immutable `messages.text`, the existing CLI projections and one event-to-message association. Apply the display folding in [SPEC §6.5](../../SPEC.md#push-notifications) once across the original body, including its trailing whitespace run. Apply `ComposerPlan::MAX_PAYLOAD_BYTES` per framed submission. Bodies over 64 KiB participate in the same planning process.

```text
[cafleet #MESSAGE_ID from #SENDER_ID] resume your work if something was running | body: TEXT
[cafleet #MESSAGE_ID from #SENDER_ID] resume your work if something was running | part: CHUNK [i/n]
```

1. Try the unchanged first form. Count the entire inserted text, including any spaces required beside an existing draft, toward 512 Unicode scalars. Exclude the existing draft, framing bytes and submit key. Check the actual insertion and combined editor with `ComposerInspection::insertion`, including the live caret, wrapping, window, collapse and plain-mode limits.
2. If either limit fails, split before delivery, even when the whole notification has fewer than 512 scalars. Reserve the repeated `part:` prefix and exactly `4 + digits(i) + d` scalars for the final ` [i/n]`, starting at `i = 1` and denominator width `d = 1`. Pack the longest nonempty scalar prefix satisfying both limits with a decimal placeholder of width `d`. Use the actual editor for part one and projected empty chat at the same geometry for subsequent parts. Preserve every scalar, including spaces at cuts.
3. If the count exceeds the reserved width, increase `d` and repack from the beginning. Stop a pass as soon as it needs another digit. Validate every piece with the actual unpadded decimal values before accepting the plan. If even one scalar cannot fit, hold the head as `composer_too_small` with zero bytes written. Retry against a fresh eligible editor. The only notification form carries the body.
4. Keep the folded text and checked byte ranges in memory for the head alone. Bound planning work per turn, yielding outside locks and transactions with a resumable cursor. Discard tentative work on a changed head, owner, editor or fit constraints. Freeze boundaries and numbering on the first accepted byte. Recheck each part against live admission. After shrinkage, wait for sufficient space for the same part.

Recipients parse the tag immediately after the envelope's ` | `. `body:` carries a complete display body, including any literal suffix that looks like numbering. For `part:`, remove the envelope and exactly one final ` [i/n]` from the notification, with canonical decimal numbers and `1 <= i <= n`, `n >= 2`. Group by database, message ID and sender, and concatenate payloads through `n` in order without trimming or inserting spaces. Act only on a complete reassembly or a successfully retrieved original. Verify a complete runtime event with `event show` before using its action.

Recover immediately on a malformed part, gap, duplicate or inconsistent total. For a contiguous but incomplete sequence, record the known ID and the time of its last new part, then yield to allow subsequent notifications. At the next turn after 30 seconds without a new part, or sooner if work depends on the body, recover by ID. An operator can use the same path after the timeout if the recipient is idle and the PTY remains silent. Run `cafleet message show MESSAGE_ID --json` in the same database and use `message.text` once. Use that command for exact text as well. Mark the ID handled after successful handling and ignore late parts for it.

### Keep the queue head through the last submission

Separate message ownership from editor slot occupancy in `Marker`. In `InputCoordinator::message_pane` and `advance_message`, observe any occupied slot and check verified clearance even when message ownership has ended or explicit work is queued. A disarmed slot accepts only the existing release evidence and grants no automatic Enter. With a vacant slot, stage a continuation for the same owner even with explicit work queued, or stage a new head when there is no owner and the explicit queue is empty. Both staging paths require no pending or finalizing explicit operation or explicit literal fence. Start a prompt or exec only when both ownership and occupancy are clear. Apply existing composer, input and observation gates at each stage. Manual input and request-bound permission handling retain priority outside an unfinished literal. Suspend delivery during a candidate or active interaction.

Add private columns to `messages` in the executable [SPEC §8 DDL](../../SPEC.md#8-database-schema). Use nonnegative integer counters `preview_total` and `preview_written`, both non-null and defaulting to zero, with `preview_written <= preview_total`. The latter counts complete literals. Require `preview_reserved_at`, a wall-clock timestamp, exactly when `preview_total > 0`. A partial unique index permits one queued reservation per recipient. Keep the reservation as the head until settlement, ahead of any newly queued row with an earlier `created_at`. Order unreserved rows by `(created_at, message_id)`. Clear all reservation metadata on release or terminal settlement. Ship under a new CAFleet version using the existing fresh-database rule. Keep the public status vocabulary and JSON unchanged.

| Boundary | Transaction in `src/broker/messaging.rs` |
|---|---|
| Before the first possible byte | Commit a reservation from `(0,0)` to `(n,0)` and record `preview_reserved_at` on the verified oldest queued row. Only this live owner with its in-memory plan may advance it. |
| Proven zero bytes for the whole message | Remove the reservation, preserving queue position and timestamp. A zero-byte deferral on a later part retains previous progress. |
| Complete literal including any closing delimiter | Compare and swap `(n,i-1)` to `(n,i)` for an intermediate part, still `queued`. On the final part atomically settle `sent` with the write timestamp. Arm Enter only after commit. |
| Unsafe continuation after possible bytes, or lost plan | Settle `uncertain` with the attempt timestamp, drop message ownership and report the message ID. Retain a disarmed slot for any possible draft until verified clearance. |

Require one matching row under the expected recipient, head, status and counters. Recheck owner and placement inside each write transaction. A failed result commit fences automatic messaging on that PTY. Use the precommitted `preview_reserved_at` as the uncertainty timestamp when recovering without a live attempt timestamp. An abandoned reservation settles as `uncertain` even at `(n,0)`, since a crash can occur after the syscall and before the result commit. A temporary zero-byte deferral preserves earlier completed parts only while the same live owner retains its plan. Persist neither draft text nor partial byte buffers.

Retire Member reservations in the owner-validated runner teardown transaction and in both recovery takeovers in `src/runtime/recovery.rs`, including `reconcile_missing_runtime`. Retire Director reservations in the same transaction as `director_session::Session::remove` or `broker::fleets::delete_fleet_rows` when it detaches the binding. Fleet deletion covers a dead launch with no live wrapper. Teardown must hold the applicable ownership and placement guards, and recovery must exclusively fence the old owner before retiring its reservation. Record the message ID through the applicable diagnostic path.

For each committed part start a fresh Enter budget and output boundary. Keep [SPEC §6.9 submission and release](../../SPEC.md#notification-submission-and-release), including verified manual submission, the zero-byte retry limit and fresh empty chat after submission. Clearing alone cannot release the slot. On intermediate clearance admit only the next part, after a fresh fit check. Track `(message_id, part_index)` in the Director and Member schedules so same-turn restaging resets the occupied deadline. Retain the 250 ms inbox and 50 ms occupied checks. Final clearance releases ordinary arbitration. A `sent` row attests to literal writes only.

### Resume a literal within one bounded attempt

Keep `Transport::write_preview` a single nonblocking syscall. Let `Delivery::drive` own immutable frame bytes and a checked byte offset, under the pane lock and the caller's original 200 ms monotonic deadline. Each part has its own pair of paste delimiters when enabled. Enter and permission answers keep their existing write protocols.

1. At first admission capture the exact original draft, caret, actual insertion including separator spaces, framing, geometry, and keyboard, editor-input, pointer and resize generations. Before each syscall obtain a fresh drain proof through the role's transport and observer. Use a continuation drain mode that retains outer input before any forwarding and drains and observes child output. Recheck healthy observation, ordinary admission, ownership, shutdown, child readiness, unchanged input and resize generations, unchanged framing and the reserved head in a zero-wait immediate transaction. Make the validation callback repeatable.
2. Validate the current editor and caret against the captured draft with exactly `k` leading insertion scalars spliced at the original caret and the caret immediately after them. Admit the previous proved `k` or a larger one through the last fully accepted UTF-8 scalar. Initially `k = 0`, so a buffered child that has yet to echo may keep the original editor. Compute the bound from the accepted bytes within the literal, excluding delimiters and any incomplete scalar. Delimiter bytes grant no extra visible text. Revoke continuation on any other editor content, caret, mode or interaction, including a redraw that regresses a proved prefix.
3. Consume the proof for `frame[offset..]`. Advance by exactly the accepted byte count, even within a UTF-8 scalar or delimiter. Record the result before releasing the transaction. For the literal, treat `Pending` from `WouldBlock`, `Interrupted` or `Ok(0)` as zero progress. Wait for writability through `PtyIo` backed by `cafleet-terminal`, outside SQLite, then retry with a fresh proof at the same offset. An interrupted wait also requires a fresh proof before any write. Every wait and retry consumes the same budget.
4. A loss of authority, pending manual input, deadline or failure before any possible byte in this part defers it if the live owner can retain the plan. After partial progress, abandon unsafe writes under the uncertainty rule. For a known open paste run `close_paste` with the cumulative offset and its separate 250 ms cleanup budget before forwarding retained input. A split opener, unknown framing or failed close stops the relay and restores the terminal. Cleanup never authorizes Enter.

### Find the first missing permission transition

Use the Member PTY path on both multiplexers. Keep herdr status optional for diagnostics. Start with the reported Claude Bash case on each, capture the baseline and fix the first failed checkpoint. Repeat through the full chain to expose any additional failure.

The Claude Code 2.1.337 pane captures suggest a missing variant in `src/coding_agent/claude.rs`. They show no `This command requires approval` line, then `1. Yes`, `2. Yes, and don’t ask again for: <command> *`, the switch-to-auto-mode choice at 3 (wrapped at 57 columns), and `4. No`. The generic Bash rule requires the approval line, the auto-tip rule expects a project-access choice at 2, and the no-tip and auto-ask forms put No at 3 and 2 respectively.

Confirm that hypothesis with native PTY replay. If confirmed, extend `bash_permission_auto_tip` with the measured second choice and wrapped tip. Require the complete bounded Bash region, operation, question, ordered menu, focus, cursor and footer. Verify the existing digit plans for 1 and 4 independently. Only those single-request choices may be sent. Test missing rows, a clipped tip, reordered labels and quoted copies.

The candidate matrix also exposed a Read file variant when Claude Code explicitly asks before reading a workspace file. Match the complete `Read(path)` operation and ordered menu with the session-wide accept-edits choice at 2. Expose only Yes at 1 and No at 3. Reject missing paths, reordered rows, incomplete labels and competing focus.

When a Codex approval wraps, preserve the displayed operation from the command opener through the last continuation, including its line breaks. Require the measured separation before the first choice. Hold partial or competing command blocks. The visible operation is part of the request identity. A resize changing the displayed operation requires fresh inspection. Keep approval of the current request independent of any persistent permission choice.

On herdr, the initial Codex and OpenCode prompts reported `composer_busy`. On tmux the OpenCode tool result reported `Permission denied: external_directory` and the final screen showed chat. A rendered prompt remains unconfirmed. Use a relative marker path inside the actual Member working directory and check the native tool result before attributing a failure to detection.

| Checkpoint | Evidence and repair boundary |
|---|---|
| Operation reaches Member | Confirm native receipt, actual menu rendering and live PTY dimensions. Inspect `input show` for a queued prompt. Resolve delivery first or trigger the same harmless operation natively and record that distinction. |
| PTY → detector | Replay sanitized ordered frames with cursor, styles, alternate screen, wrapping, redraws and resize intact. Compare `Detector` rule, region, operation, focus and single-request choices with the visible form. Fix terminal reconstruction or the evidenced backend matcher in `src/coding_agent/`. |
| Detector → episode | Trace `ObservationController` and `EpisodeTracker` through timer polls even without new output. Hold ordinary input immediately. Require 100 ms of stable semantic evidence to open and 250 ms of verified noninteraction to close. |
| Episode → inbox | Trace `EventWriter` and `persist_transition`. Locate `member_runtime_events` by run and event sequence in the disposable database independently of previews. Check writer diagnostics, rejection or archive reason. Verify one `interaction_opened` with `permission_request`, its interaction and the pinned Director's inbox message in one commit. |
| Inbox → decision | Compare `event show`, `message show`, `doctor` and the native editor. Verify the event's `review_permission_request` action and run its `inspect_argv`. Require visible, tested capability, a fresh token and the supported decisions. Track failures of inspection separately from notification delivery. |

Preserve an episode across redraws and resizes with the same semantic fingerprint. Keep significant operation spacing and displayed line breaks. A changed fingerprint after rewrap requires stable replacement and fresh inspection. After closure, even the identical command opens a new episode. Clipped, ambiguous or competing forms hold ordinary input for manual review. Quoted transcript text, questions and trust dialogs grant no permission decision.

For the two OpenCode Shell layouts, bind the opening rule to the durable event and the selected plan to the freshly observed layout. A switch between the layouts with an unchanged command keeps the episode and revokes the old token. Require a fresh inspection. A denial must enter the reason screen for the newly selected layout. A different reason screen or a layout change between answer stages stops the plan.

Use `permission respond` with the verified interaction, event, Director, run, owner epoch, token and one decision. Revalidate the live request and measured stage gates before writing. Reject stale authority before any answer byte. Keep authorization with the host. Verify execution and closure independently of an accepted response. Keep stored evidence metadata-only.

---

## Implementation

### Step 1: Capture the baseline

- [x] Reproduce #749 on macOS with a Codex Director, a 125-column by 69-row editor, the 1,099-byte ASCII body and a short follow-up. Record child bytes, broker status and slot transitions. <!-- completed: 2026-12-19T23:12 -->
- [x] Trace #750 on tmux and herdr using Claude Code's default policy. Record the first failing checkpoint and preserve sanitized native sequences for replay. <!-- completed: 2026-12-19T23:12 -->

#### Baseline on 2026-12-19

CAFleet 0.39.2 on macOS with tmux 3.8 and Codex 0.177.3 at 125×69 reported a literal write failure after 1,022 bytes on the 1,099-byte ASCII case. The editor displayed `[Pasted Content 1016 chars]`. Message 1 settled as `uncertain`, the Director stayed in `waiting_for_clear`, and message 2 remained queued.

Claude Code 2.1.337 with the default policy displayed the Bash menu on tmux 3.8 at 130×46 and herdr 0.9.5 at 57×38. Direct event queries found no opening within 15 seconds. Native replay first failed at the detector, which returned `Hold(Unknown)` before the episode tracker could establish a candidate. The second choice showed `/usr/bin/touch *` on tmux and the complete operation on herdr, with the argument on a continuation row. The third choice also wrapped on herdr.

### Step 2: Plan and account for multipart delivery

- [x] Implement folding, fitting and numbering. Test 512/513 scalars, draft separators, narrow geometry, minimum holds, `[10/10]`, multibyte round trips, literal numbered suffixes in both forms, spaces at cuts and bodies over 64 KiB. Test recovery after a missing tail at the receive deadline and one handling of the ID when late parts arrive. <!-- completed: 2026-12-19T23:19 -->
- [x] Implement reservation, settlement and slot transitions. Test shrink and regrowth, interruption between parts, backdated enqueue, competing explicit input, owner loss including a dead Director launch, commit failure and restart at each boundary. After a partial write, verify manual submission and fresh empty chat release the disarmed slot and unblock queued explicit work without automatic Enter. <!-- completed: 2026-12-19T23:19 -->
- [x] Integrate bounded writes in both loops. Inject short writes inside both delimiters and UTF-8, unchanged and matching or conflicting redraws, timeout, resize and late human input. Inject `WouldBlock`, `Interrupted` and `Ok(0)` after positive progress and verify writability waits and fresh proofs at the same offset. Assert exact child bytes, cleanup before outer input, Enter counts and FIFO progress. <!-- completed: 2026-12-19T23:19 -->

#### Delivery checks on 2026-12-19

The macOS candidate delivered the 1,099-byte body in three numbered submissions followed by the short message on each Codex recipient path. The provider received the folded body in order and `message show` retained the original. Scripted PTYs tested offsets within framing and UTF-8, readiness waits, redraws, resize, retained input and cleanup. Reservation tests covered teardown, recovery and rollback.

The 30-second recovery rule is a recipient procedure. A simulation using a stored 480-character broker message withheld the second part, checked that no action occurred at 29,999 ms, recovered the original at the 30,000 ms turn and ignored the late second part. The handler ran once.

### Step 3: Repair and verify permission handling

- [x] Add native screens and rule and answer citations to `assets/conformance/screens/<backend>.json`. Add failing inline Rust tests at each affected checkpoint, repair it and replay positive and adversarial sequences. <!-- completed: 2026-12-19T23:25 -->
- [x] Hold the Director editor behind a multipart message while a permission request opens. Verify durable inspection before delivery, ordered notification after clearance, rejection of stale actions and resumed Member input. <!-- completed: 2026-12-19T23:19 -->
- [x] Run the live matrix below with the candidate. Repeat #749 and confirm actual native receipt of each part and the follow-up on both recipient paths. <!-- completed: 2026-12-20T09:21 -->

#### Permission checks on 2026-12-19

CAFleet 0.40.0 was built from the worktree and run on macOS with tmux 3.8 and herdr 0.9.5. Each case used a fresh database, native client and disposable working directory with a loopback provider and a rejecting external proxy. The native tools performed real file operations. In each successful run the Member was run 1, owner epoch 2. Episode 1 opened interaction 1 and event 1, notified the Director through message 1, and closed through event 2. The held-inbox case used message 2 for the opening. Inspection was visible and tested. Separate allow and deny runs checked the tool result, target effect, subsequent closure, queued follow-up and stale-response rejection.

| Native client and policy | Cases and observations |
|---|---|
| Claude Code 2.1.337, default | `claude-bash-permission-auto-tip` passed on tmux at 130×46, herdr split at 57×38 and 115→103 columns, and zoomed at 171×43. Resizing to 57 columns on tmux and 58 on herdr preserved the interaction. With the Director picker open, inspection succeeded while messages 1 and 2 were queued. After clearance the three head parts preceded all three event parts. |
| Claude Code 2.1.337, file tools | Read file, Edit file and Create file passed on tmux and zoomed herdr. A relative read with an explicit ask rule exercised the session-wide second choice. The external target rendered the reading-specific second choice. Only 1 and 3 were actionable. On allow the read returned the fixture contents, the edit changed the file and the create wrote the expected contents. Refusals produced none of these effects. |
| Codex 0.177.3, on-request, workspace-write, no daemon | `codex-exec-approval` passed on tmux and herdr split and zoomed. A 130→90 column resize exposed a post-approval footer variant. The follow-up was sent but the runner held an unknown screen. Recognizing a fully styled wrapped title immediately above the blank final row in horizontal-rule chat restored submission. Both decisions then passed at 90 columns and on herdr at 115→103. Denial showed cancellation of the exact command and a matching aborted tool call, with the file absent. |
| OpenCode Mini 2.4.5, cafleet-ask, opencode-go/gpt-6-luna | Shell permission passed on tmux, attached herdr split at 114→102 columns and zoomed herdr. Direct native triggering separated the permission check from an explicit prompt whose immediate transition to a menu lacked independent composer proof. That prompt retains `submit_unconfirmed`. Denial returned the matching declined tool call and left the target absent. |

When resizing obscured the verified Claude request at 35 columns on tmux and 61 on herdr, inspection offered no decision. Reusing the prior authority added zero Member input bytes and left the marker absent. These manual-only cases are separate from the verified wrapped menu.

The repeated Claude request on both multiplexers used the same target. The second opening received episode 2, interaction 2, event 3 and message 4. The explicit user-settings Bash rule with choices 1 and 2 also passed independently on tmux and herdr. Read, Edit and Create passed on the attached split after resizing.

A longer Codex command initially exposed only its first row through inspection. Preserving the two continuation rows restored the full operand and made changes to the last row invalidate the old request. On tmux and herdr the rewrapped request opened episode 2, event 3 and message 3. Allow created the target. Deny returned the matching aborted tool call, left the file absent and released queued input. The cancellation banner elided the long argument. Both wrapped denial reruns verified the matching tool call, absence of the marker, closure, follow-up delivery and rejection of a stale answer. The full-banner assertion remains unverified for this rendering. The short-command runs verified the complete banner. OpenCode also replaced the episode when the displayed operation rewrapped.

The OpenCode Mini cost footer occurs with an integer count or a count and percentage. Require the measured foreground colors, separators and currency field to identify an idle composer after permission closure. Ordinary Shell passed at 58 columns on tmux and 57 on herdr. Compact Shell passed both decisions at 55 columns on tmux and on the initially narrow herdr split.

Changing the OpenCode layout while the same command stayed visible exposed two separate errors. Reservation compared the answer plan to the opening layout, and the denial continuation expected the original reason screen. Binding the opening event independently and checking the live layout at each stage fixed both. Separate allow and deny requests passed on herdr split at 114→53 and 54→114 columns and zoomed at 141→54. Each retained episode 1, used a fresh inspection and released the queued follow-up. The regression tests reject the earlier token and withhold the final Enter on a mismatched reason screen.

### Step 4: Publish the contract and validate

- [x] Align SPEC §§6.2, 6.5, 6.9, 8 and 9.3, bundled skills and site documentation. Remove the fetch notice, update `SHORTEST_MESSAGE_FORMS` and capture and validate the notification evidence below. <!-- completed: 2026-12-19T23:25 -->
- [x] Run `mise //:test`, `mise //:lint`, `mise //:typecheck`, `mise //:build` and `mise //docs:build`. Record outcomes and live evidence in this design. <!-- completed: 2026-12-19T23:26 -->

#### Validation on 2026-12-19

The root mise tasks `//:test`, `//:lint`, `//:typecheck`, `//:build` and `//docs:build` passed with auto-install disabled. The workspace test run passed 1,441 CLI tests, 42 terminal tests and 3 doctests. Thirteen tests were ignored. The live probes used local release builds during iteration. The last build repeated the OpenCode layout transitions. The installed CLI serving the active fleet was left unchanged.

The provider verified the original message and delivered literals on Director and Member for both multiplexers. Thirty-six sanitized pre-Enter frames replay the exact single and split notifications. The captures restaged the confirmed literals in the same native editors. Codex admitted 512 scalars and split 513 into lengths 512 and 84. Claude admitted 456 and split 457 into 456 and 84. OpenCode admitted 380 and split 381 into 380 and 84. These totals include repeated envelope and numbering overhead.

#### Notification conformance

In `assets/conformance/screens/<backend>.json`, cite notification fixtures separately from plan evidence for each supported recipient role on tmux and herdr. At sufficient geometry, capture a fitting 512-scalar notification and the numbered parts of a notification that would require 513 scalars in single form. Where a native plan imposes a lower limit, capture that boundary and the split or hold just above it. In `src/coding_agent/terminal.rs`, validate the cited role, multiplexer, exact rendered literal and scalar count on replay. Exercise 512/513 in planner tests for both recipient paths with geometry and framing that admit the scalar boundary. Assert that the 513-scalar input stages only fitting numbered parts and preserves the full folded body. Recapture affected minimum-geometry screens with the new message forms.

Keep the §9.3 plan validators and citations for each explicit `submission/prompt`, `submission/exec` and `director_pty` subject at the declared native plain limit or the existing 4000-scalar evidence boundary for a null limit. Keep their independent framing, wrapping and post-submit checks. A notification fixture establishes the delivery boundary, and a plan fixture establishes native composer behavior under its measured plan.

### Live matrix

Follow the [backend acceptance procedure](../../docs/docs/contributing.md#extend-a-coding-agent-backend) in disposable fleets. Exercise every supported permission form at normal and narrow widths, wrapped and during resize, independently on tmux and on herdr split and zoomed panes. Include a below-limit manual case. Start with Claude Code's default configuration, Codex `on-request` with `workspace-write` and no daemon, and OpenCode Mini `cafleet-ask` with `opencode-go/gpt-6-luna`.

For each backend, form and placement record date, build, native and multiplexer versions, policy, dimensions, receipt, rendering, rule, run, episode, event and message IDs, inspection capability and outcome. Exercise allow and deny on separate requests with fresh disposable targets. Record the native tool result for the specific request and the operation-specific effect, then confirm closure and delivery of a queued follow-up. For Bash, require native execution and the expected file for allow, and explicit native refusal of the request and file absence for deny. Keep design 274's Codex deny result unverified until native refusal is observed in a candidate run. Record an unproduced prompt or unavailable environment as unverified with its last confirmed checkpoint.

#### Claude Code follow-up on 2026-12-20

With a Claude Code 2.1.337 Director and a disposable Member, the initial auto-mode Bash probes showed the menu while the event table stayed empty for 15 seconds. The Member showed a rule explanation without a vertical gutter. Replaying the captured text returned `unmatched-screen`. Matching the explanation and its adjacent hint as a pair restored the opening. Both single-request digits bind to the boxed operation. Mixed hints, empty or unclosed patterns and incomplete explanations fail the replay checks.

| Member version and mode | Reproduction | Observed rule | Allow / deny |
|---|---|---|---|
| 2.1.325 default | Run a disposable marker script by absolute path. The client shows `This command requires approval`. | `claude-bash-permission` | 1 / 4 |
| 2.1.325 auto | Set the user ask rule to `Bash(/usr/bin/touch CF275_*)`. The explanation starts with `Ask rule`. | `claude-auto-ask-permission` | 1 / 2 |
| 2.1.337 auto | Ask for `Bash` or the same command pattern. Both explanations end in `overrides auto mode.` | `claude-auto-ask-permission` | 1 / 2 |
| 2.1.337 default | Ask for the command pattern. The explanation ends in `says to ask.` | `claude-auto-ask-permission` | 1 / 2 |
| 2.1.337 default | Set `permissions.disableAutoMode` to `disable`. | `claude-bash-permission-no-tip` | 1 / 3 |
| 2.1.337 auto | Read a sentinel in the disposable home outside the working directory on the first such request. | `claude-read-outside-permission` | 4 / 3 |

The macOS release build with SHA-256 prefix `f543fc2050e4` passed 48 runs. Each configuration passed separate allow and deny runs at 130×46 on tmux 3.8 and 232×43 on zoomed herdr 0.9.5. For each observed rule on each Member version, resize runs covered allow at 130→90 columns on tmux, deny at 232→112 on zoomed herdr and both decisions at 115→103 on a herdr split. Each retained run 1, episode 1, interaction 1, event 1 and inbox message 1. Inspection offered tested decisions. Allow created the expected marker or returned the read sentinel. Deny returned a refusal and withheld the effect. Event 2 closed the request, the queued follow-up reached the loopback provider and the stale answer failed. The workspace suite passed 1,442 CLI tests, 42 terminal tests and 3 doctests with 13 ignored.

#### Coverage limits

The Claude Code runs cover the native wording for the indicated Member versions. The older vertical-gutter Ask rendering has recorded-screen coverage. The Codex patch attempt produced no separate approval menu. The verified Codex permission contract covers exec approval.
