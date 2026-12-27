# Simplify message notifications and trim redundant CLI surfaces

**Status**: Complete
**Progress**: 7/7 tasks complete
**Last Updated**: 2026-12-27

## Overview

Deliver each inbox message as one notification. Keep short messages inline and use a message ID reference when the body cannot fit. Remove member descriptions, the capture content digest, the fleet detail command, and redundant member and exec output fields while preserving native input workflows.

The baseline is repository `main` at `621e967c` (0.43.0). Use that source for the implementation and validation.

## Success Criteria

- [x] `member create` accepts a name and launch prompt without a description. The schema has no member description column. Member detail and the nested Director in fleet creation expose the specified fields without description or registration status. Member detail text retains runtime status.
- [x] `member capture --json` returns `member_id,pane_id,lines,content,captured_at`. `fleet list` provides the live fleet registry, and `fleet show` is absent from the CLI command registry.
- [x] `member list` renders exactly the six roster columns specified below. Its JSON keeps both nullable activity timestamps, preserves their stored values, and rejects an invalid selected timestamp in either direction. `member exec --json` exposes the delivery outcome through `delivery.status`.
- [x] A fitting ordinary notification delivers its complete folded body. An ordinary notification that overflows delivers one fetch reference, and `message show --json` in the original database returns the exact body. A bound runtime event keeps its compact, verified event reference.
- [x] Both recipient roles preserve FIFO, verified composer admission and submission, durable message accounting, and conservative recovery after a possible write. A blocked reference leaves the message queued without writing.
- [x] `member exec` and `member prompt` preserve their authorization, input semantics, durable admission and result guarantees. The Lean contracts, runtime checks and recorded screens agree on the new surface.

---

## Specification

### CLI and database

| Surface | Result |
|---|---|
| `member create` | Remove `--description` and its registration argument. The launch prompt carries the assignment. The worker create result retains its existing fields. |
| `member show` | Remove the registration status token from text and the root `description` and `status` keys from JSON. The text first line is `<member_id> <name> window=<window_label>`, with `(pending)` for unpublished placement. Keep runtime, observation and message-delivery lines when present. JSON keys in order are `member_id,name,registered_at,kind,placement,runtime,message_delivery`. |
| `fleet create` | Remove `director.description` and `director.status` from JSON. Text stays `<fleet_id> director=<member_id>`. JSON keys in order are `fleet_id,name,created_at,director`. The nested Director keys in order are `member_id,name,registered_at,kind,placement,runtime`, with `runtime` null at creation. |
| `member list` | Remove the text column and JSON row key `idle`. Text keeps the count line and the columns `member_id name kind backend window pane_id`, in that order. Keep the existing alignment through `window`, with the pane label ending the row. Use `(pending)` for unpublished window and pane labels and `0 members.` for the empty roster. JSON is an array with row keys in order `member_id,name,kind,placement,last_sent,last_recv` and the existing placement object. Both formats sort by ascending member ID. |
| `member exec` | Remove the JSON key `dispatched`. Return keys in order `member_id,pane_id,coding_agent,command,input_id,delivery`. Keep `delivery` keys `status,method,reason` and their existing submitted and queued values. Keep the existing text responses, including the “was not dispatched” diagnostic, and the existing exit behavior. |
| `member capture` | Remove `content_sha256` from the JSON result and the capture-specific digest computation. Preserve content, ANSI selection, line limits, capture time and errors. Keep hashing for receipts, locks and evidence. |
| Fleet registry | Remove the `fleet show` parser branch, help entry and command-only formatters. Use `fleet list` to identify active fleets and their Directors. A deleted fleet remains a stored record for lifecycle and history operations. Preserve shared internal fleet lookup and validation. |

Member detail and fleet creation already select active registrations. Keep persisted `members.status` and lifecycle validation. Keep `runtime.status` for member runtime state and `delivery.status` for input delivery outcomes.

For each active roster member, select `last_sent` and `last_recv` independently using the existing SQL `MAX(created_at)` over stored timestamp text by sender and recipient, respectively. Include messages in every delivery state. Return the selected strings verbatim and use null for a direction with no rows. Before emitting either text or JSON, validate each selected non-null value, in sent-then-received order, using the existing RFC 3339 parser and its accepted forms. On failure, report the existing invalid stored value diagnostic for `messages.created_at` with the offending string and emit no stdout. Selection operates on stored text and validation covers the selected values. Remove the roster clock read, elapsed-age calculation and idle formatter.

Treat these CLI removals as breaking changes. Clap handles the removed flag and subcommand through its standard parse errors. Update shipped skills, examples and current contracts in the same change.

Use 0.44.0, the next minor release from 0.43.0, for these breaking CLI and schema changes. Set the version in `Cargo.toml`, `Cargo.lock` and `.bumpversion.toml` together before running the changed schema. CAFleet checks the application ID and exact release version. Setup initializes the new schema in the new version's default database or at an explicitly selected empty path. Existing databases keep their version marker, rows and reservations and remain accessible through the matching release. An explicit path to an older database continues to produce the existing incompatibility diagnostic. Finish or recover any outstanding delivery using its matching release and database. The release introduces no migration, rewrite, transfer, or cross-release replay.

Until both schema edits in Steps 1 and 3 are complete, validate intermediate builds with in-memory databases or new empty paths selected explicitly with `--database-url`. An intermediate database shares the 0.44.0 version marker with the final schema, so discard it after its validation run. Initialize the release validation database at a fresh path from the complete schema after Step 3. For the default-path check, use an isolated test environment where the 0.44.0 default path starts empty.

### Notification wire format and lookup

Use the existing envelope and resumption instruction. The following forms show literal notifications for message 42 from member 7.

```text
[cafleet #42 from #7] resume your work if something was running | body: Review ready.
[cafleet #42 from #7] resume your work if something was running | fetch
```

The header supplies the sole message ID. Interpret the entire tag after the envelope. With `body: `, take everything after the tag as the rendered body, including text that looks like a tag, header, JSON or numeric suffix. With exact tag `fetch`, read `cafleet message show 42 --json`. Use the receiving fleet's original database and append `--database-url URL` for a non-default database as a separate argument. Derive all arguments from the validated header and fleet context. In both roles, carry the trusted receiving member ID from that context through Lean `Agent.Input.preview` and `.recover` to `Agent.recover`. Validate the returned record against the expected message ID, sender and recipient before acting. Use `message.text` as the original body. A failed lookup or mismatched record leaves the logical message unhandled so it can be retrieved again in the correct context. After handling, deduplicate by database identity and message ID. Preserve the existing known-ID recovery path when the notification is missing or malformed.

For ordinary messages, fold CRLF, newlines, tabs, controls and trailing whitespace with the current inline rendering rules. Measure the complete candidate, including the envelope, against the 512 Unicode-scalar limit, the selected framing's literal limit and the live verified editor's insertion and geometry rules. Choose the complete inline candidate when it fits. Otherwise, check the fetch literal against the same fit rules. Bound candidate rendering and fit checks independently of stored body size. Let the body budget be 512 minus the scalar length of the inline prefix. Inspect at most twice that budget plus one input scalar before folding, because CRLF is the only contraction and maps two scalars to one. An input exceeding twice the budget goes directly to fetch. Run the existing trailing-whitespace logic only on input within the bound. Preserve the full stored-body read and transactional equality and event-association recheck before reservation in `src/runtime/preview.rs`.

If the fetch literal itself cannot fit, retain the head in `queued` and report the existing too-small hold. Re-evaluate on a fresh eligible observation, such as after resizing. Busy or unverified editors retain the existing admission holds. One plan owns one literal. Freeze that literal once the attempt reserves the head, and apply the existing invalidation and fencing rules if editor, framing or ownership evidence changes.

A durably associated runtime event continues to use its existing `body: ` form with the compact event JSON and its existing hold if that form cannot fit. Event classification rests on the stored association and original database, including when an ordinary body is byte-identical to an event. The Director still verifies runtime-event identity, association and authority with the durable lookup before acting. The regular message lookup retains the original full text for both classes.

### Single-notification accounting

Keep `preview_reserved_at` as the sole persisted reservation marker. A non-null timestamp requires a queued message, and the partial unique index permits at most one reservation per recipient. Remove `preview_total` and `preview_written`. Select the reserved row first. Select other queued rows by `created_at,message_id`. Exclude terminal states from admission and keep status projection and diagnostics tied to the affected message ID.

| Boundary | Required behavior |
|---|---|
| Before any PTY write | Reserve the selected head once and validate its recipient, ID, timestamp and owner before writing. If the same owner proves zero bytes were written, release the reservation and leave the head queued. |
| Literal write and accounting | Retain the single attempt's byte offset and framing. After the full framed literal write, atomically clear the reservation and set `sent` using the original completion time, including on retry. `sent` records the literal write and can coexist with an unsubmitted draft. Pending accounting blocks automatic Enter. |
| Submission and clearance | After accounting commits, automatic Enter requires a fresh match of the staged literal or its verified paste representation and intact submission authority. Preserve input invalidation and submission key evidence. Release the occupied slot to later automatic input once accounting has committed and fresh editor clearance has been verified. Preserve verified manual submission and clearance observed while accounting was pending, so a delayed commit releases that slot without another Enter. |
| Possible write or owner loss | Preserve pending accounting and retry only that storage operation while its evidence and ownership still hold. Fence conflicting evidence. Retire unverifiable reserved writes to `uncertain` without replay. Use the retained attempt time when validated and the reservation time when ownership loss leaves only durable reservation evidence. |

Keep the current scheduling and priority rules for human input, events and direct input. Collapse part-indexed notification identities to message attempt identities. A single literal can still require multiple low-level write calls to advance a confirmed byte offset. The single-attempt rule prevents reissuing a potentially written prefix or starting another notification for that reservation without a proven zero-byte release.

### Native input guarantees

`member exec` submits a validated shell command through the native `! ` path. Keep file and stdin input, Director authorization, and the native host's working directory, environment, approval flow and command result. `member prompt` submits a validated single line of native input, including slash commands such as `/goal`. Keep its Director authorization and native editor behavior.

Both commands retain their delivery status and exit semantics, measured framing and submission evidence, guarded write paths, durable receipts, and at-most-one-attempt and fencing rules. Keep accepted FIFO deferral, receipt lookup, first durable result publication, stale-target handling and evidence-based reconciliation. SQLite persists the accepted `ready` receipt, payload digest and deferral metadata. The owning runner retains the literal in its in-memory `QueuedInput` until the entry is delivered or retired. Automatic retry depends on that runner. Settle zero-byte deferred work as `not_submitted` with `runner_stopped` on orderly shutdown or `runner_lost` on owner loss. After a possible write, retain the existing uncertainty and reconciliation path. A busy native agent with a verified empty editor can have native queue behavior distinct from CAFleet's deferred queue. Verify submission and native completion at their existing evidence boundaries.

### CLI simplification rationale

The exec submission Boolean duplicates `delivery.status == "submitted"`. Registration status is constant in the two affected public projections. The roster's elapsed age is derivable from its activity timestamps and can be mistaken for native session idle time.

`member press` supports authorized manual recovery through ordered key sequences, including clearing a held editor or interrupting a native turn. The structured exec and prompt paths retain their distinct shell and slash-command capabilities.

Pre-write deferral preserves durable acceptance, FIFO ordering and automatic retry while immediate admission is blocked. `input show` and result notifications expose acceptance and the eventual outcome. Post-write recovery preserves at-most-one-attempt behavior after a possible write, and `input reconcile` lets the Director settle an uncertain operation using evidence.

---

## Implementation

### Step 1: Trim the CLI and member schema

- [x] Remove the description from schema, registration, row decoding, options, presentation and nested Director output. Trim the capture digest and fleet show command. Remove the specified `status`, `director.status`, `idle` and `dispatched` output keys from Rust and Lean, and update the text projections. Keep lifecycle status checks, runtime status, shared timestamp parsing and input receipt semantics. Update Lean storage for description removal and `Broker.memberActivity` and `Broker.listMembers` for per-direction timestamp selection and validation without a clock. Retire the roster idle formatter and its contract links. Apply the release version change and follow the disposable database procedure for intermediate validation. <!-- completed: 2026-12-27T17:46 -->

### Step 2: Plan and receive a single notification

- [x] Implement bounded inline/reference selection in `src/runtime/preview/plan.rs` and update producer consumers. Replace Lean notification and `Agent.receive` assembly logic with the same fit selection, exact fetch grammar, original-database lookup and retry/deduplication contract. Update CAFleet member and Director receive procedures. Check that exact fetch triggers immediate lookup, inline text resembling fetch is delivered as data, and a mismatched recipient leaves the same ID retryable until a matching lookup yields one exact receipt. <!-- completed: 2026-12-27T17:45 -->

### Step 3: Reduce notification storage and runner state

- [x] Replace multipart counters, continuation state and indexed targets with a single reservation and attempt across `src/db.rs`, `src/broker/messaging.rs`, the preview and marker paths, and runner lifecycle consumers. Preserve verified editor handling, pending accounting, ownership fencing, recovery and native-input priority. <!-- completed: 2026-12-27T17:43 -->

### Step 4: Carry the delivery proofs forward

- [x] Update the Lean storage and queue models, runner scheduling and message lineage, `lean/Verify.lean`, `lean/SpecReview.lean`, root imports and SPEC links. Replace the multipart traces with single-literal traces covering reserved-head uniqueness, a single attempt, accounting before automatic submission, a committed `sent` row while the draft is still visible, occupancy through fresh clearance, saved manual clearance during pending accounting, conservative takeover, and original completion time on retry. Transfer reusable resize, write-boundary and accounting checks to the new traces. Keep native-input witnesses and theorem obligations. <!-- completed: 2026-12-27T17:55 -->

### Step 5: Update runtime checks and measured screens

- [x] Replace multipart-only runtime scenarios with distinct inline, overflow and recovery checks. Exercise the full 512-scalar boundary, framing or geometry overflow, failure to fit the reference, exact lookup including control and whitespace preservation, non-default database selection, and event-association distinction. Verify durable rows and PTY bytes under contention, partial writes and owner loss. Rerun prompt and exec regressions covering zero-byte deferred cancellation on stop and loss separately from reconciliation after a possible write. Update `.claude/skills/cafleet-screen-refresh/record.py` and replace the multipart `NotificationBoundary` and minimum-part hold assertions in `src/coding_agent/terminal.rs`. For each supported backend, recipient role and multiplexer combination, pair the measured inline boundary with overflow at boundary plus one. Include lower framing limits such as Claude's 456 scalars. Record the original message size and ID separately from the rendered literal, and check one exact fetch with exact body lookup or an evidenced no-fit hold with zero writes. Refresh affected fixtures in `assets/conformance/screens/` from supported native sessions, update citations, retire superseded part screens and replay all recorded screens. <!-- completed: 2026-12-27T17:43 -->

### Step 6: Align shipped references

- [x] Update `SPEC.md`, the documentation site, shipped skills and affected examples and tooling. Remove obsolete options, fields, parser rules and multipart recovery instructions from live surfaces. Document the fetch path, original database selection and release-specific setup. Preserve published historical designs and evidence in their historical context. <!-- completed: 2026-12-27T17:45 -->

### Step 7: Verify the release contract

- [x] Run `mise //:test`, `mise //:typecheck`, `mise //:lint`, `mise //:proof` and `mise //docs:build`. Using the complete schema, check that 0.44.0 setup creates the new default path and that an explicit 0.43.0 database is rejected as incompatible and remains unchanged. Update exact ordered JSON and text checks for the changed outputs, including member detail with runtime status, the nested Director, active and pending roster rows, and submitted and queued exec receipts. Adapt the roster checks to cover raw directional maxima and missing activity. For each malformed case, send between a worker and the active Director, then deregister the worker so the malformed selected timestamp occurs only on the Director's roster row. Test malformed `last_sent` and malformed `last_recv` independently, with a lexically greater valid timestamp in the other direction on that row. In each case verify that both output modes fail with empty stdout and a diagnostic identifying `messages.created_at` and the offending string. Check CLI help, native notification boundary evidence and the existing native input delivery and manual key regressions. <!-- completed: 2026-12-27T18:01 -->
