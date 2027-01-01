---
name: cafleet-screen-refresh
description: >-
  Record and recheck CAFleet native terminal screens across installed coding
  agents and multiplexers. Use for a batch recording refresh, a frontend
  upgrade, a missing approval or question, or drift in composer or inbox
  delivery. Maintainer-invoked only.
---

# CAFleet screen refresh

Use real installed clients and the ordinary Go release candidate. A loopback
provider supplies deterministic tool calls. Each case has its own home, scratch
files, database and multiplexer server. This checks native rendering and
CAFleet's response to it. Provider behavior and model quality are outside the
measurement. The retained `cafleet-terminal` Rust library has its own checks and
version.

## Plan and run

1. From the checkout root read [the recording procedure](../../../docs/docs/contributing.md#native-screen-recording),
   [the specification guide](../../../SPEC.md) and the recorded evidence under
   `assets/conformance/screens/`.
   Compare the backend files under `assets/conformance/screens/` and their
   citations with the registered behaviors. Identify the installed frontend
   versions and any Director version gates before interpreting failures.
2. For the first Go release rehearsal, make a disposable copy of the proposed
   cutover tree and run the pinned `bump-my-version bump minor` once there. For
   the bump merge, use the verified bumped tree directly. Run `mise //:build`
   in the bumped checkout to produce `target/release/cafleet`. Verify that its
   `--version` matches `VERSION` and the approved release inputs. Use this
   uninstrumented binary for native acceptance, including `permission-argv`.
   On macOS with Python 3.9+, the native CLIs, tmux
   and herdr on PATH, run the command below. Use a new results directory
   for each attempt. The runner uses a local HTTP provider, dummy credentials
   and a rejecting proxy. It needs local sockets, PTYs and process inspection.
   It performs real operations on disposable markers, including one-request
   permission answers. Keep any existing user fleets and installed assets intact.

   ```sh
   python3 .claude/skills/cafleet-screen-refresh/record.py --binary /absolute/path/to/bumped-candidate/target/release/cafleet --results /absolute/path/to/private/results
   ```

3. Run the full matrix by default. Use `--help` for focused retries.
   If a version gate blocks registration, use `--backend NAME --director PATH`
   with an absolute path to a supported build of the same frontend. The
   Member still runs the installed version. Credit Director results only to
   the selected build. Use `--form bash --wrapped --resize-width 90` for
   reflow, `--mux herdr --split` for split panes, and
   `--form bash --resize-width 35 --obscured` when the target form clips.
   Preserve independent results even when an earlier case fails. Inspect `summary.json`,
   the case journals, ANSI frames and timestamped Member PTY traces. Report
   the first unverified checkpoint per failed case. Treat raw data as private.
4. Reconcile the live scope with every citation subject. Check editor admission,
   empty-only staging, exact pre-Enter text, edit disarm, manual submit and fresh
   clearance. Verify the native launch argument contains the generated startup header
   and ready command followed by the literal prompt. Exercise prompt and native exec
   independently. For both receivers, submit bodies at and one scalar above the
   512-scalar trial boundary and check that the native client receives the exact fetch
   reference in both trials. Compare Member input bytes with the literal's framing
   and Enter. Run the [Director write trace](#director-write-trace) for the same
   boundary trials. Fetch each original body by ID through the disposable database.
   Verify automatic lookup separately by checking the native client receives the
   attached context after enabling the reviewed hook in the disposable configuration.
   Use `--body-boundary-scalars` for a focused boundary trial at a different size.
   For each supported question and permission layout, compare the visible form
   with the durable opening. Fetch the associated inbox message and event through
   the same database. Verify their IDs, envelope and payload, then derive the
   permission inspection command from the verified facts. Exercise allow and deny on separate
   requests and verify the specific result, file effect, closure and queued
   follow-up. Inspect split and zoomed panes and repeat narrow, wrapped, resized
   and obscured cases where relevant. Distinguish live, replay-only, unavailable
   and unsupported cases. Preserve gaps explicitly when a form cannot be induced.
5. With a requested fix, update the owning Lean contracts and affected guide
   and documentation links first. Check the minimum Director version and live
   editor independently. Preserve earlier layouts. Add reviewed native screens
   with independent expected observations, styles, geometry and masks under the
   owning backend. Cite the applicable subjects and put adversarial Go CLI
   variants in `_test.go` files beside the owning code.
   Use the original capture as evidence. Never derive the expected answer from
   the detector under test. Rerun affected cases on the rebuilt binary.
6. Run `mise //:proof`, `mise //:test`, `mise //:lint` and `mise //:typecheck`, plus
   `mise //docs:build` for site changes. Run the retained library's checks
   independently when changing that crate. See the [Rust terminal library
   commands](../../rules/commands.md#independent-rust-terminal-library).
   Report the date, versions, build, per-multiplexer results, gaps and artifact
   locations. A passed replay establishes coverage of the recorded layout only.

## Live permission arguments

Use the ordinary bumped Go release candidate. The controlled Go startup fixture
checks the prepared permission segment with a synthetic child. Run the separate
live comparison against the installed native clients on tmux and herdr.

```sh
python3 .claude/skills/cafleet-screen-refresh/record.py --binary /absolute/path/to/bumped-candidate/target/release/cafleet --results /absolute/path/to/new/report-directory --form permission-argv --jobs 1
```

Run the command from the candidate checkout root. Select a focused retry with
`--backend NAME` or `--mux NAME`. With one backend selected, pass
`--permission-mode MODE` for a specific launch policy or
`--permission-mode omit` for its default. The probe reads the actual native child argv
from the isolated PTY shim. It checks the positional permission slice against
the independently expected tokens and the member run's resolved mode. The
startup prompt, explicit model and surrounding native options also exercise
the report's privacy check. The probe observes native startup output. The
standard recording scenarios exercise completion of the first provider turn.

Share only `summary.json`. A passed row includes backend, multiplexer,
versions, resolved mode, permission tokens and comparison status. A failed
row identifies the case and its fixed failing checkpoint and makes the
command exit nonzero. Both paths scan the serialized report for private launch
markers before export. The disposable private working directories hold the
journal, provider records, raw argv, snapshots, traces and errors during the run.
Report any observations unique to the synthetic driver as optional coverage.

## Director write trace

Run `--form notification` on the bumped Go candidate and keep the results.
Make a second disposable copy of that same bumped tree and apply
[director-input-trace.patch](director-input-trace.patch) there. The patch records
only the raw bytes that the native PTY accepts from the Director's programmatic
notification writes, including framing and Enter. The native executable uses
the ordinary launch and registration path. Keep the
patch alongside the recorder as a test input, outside the shipping inventory
and embedded assets. Build the instrumented executable in the disposable copy
and run the same notification cases with a separate private results directory.

```sh
patch -p1 -i .claude/skills/cafleet-screen-refresh/director-input-trace.patch
mise //:build
python3 .claude/skills/cafleet-screen-refresh/record.py --binary /absolute/path/to/private/trace-copy/target/release/cafleet --results /absolute/path/to/private/trace-results --form notification --trace-director-input
```

Use the same backend, mux, viewport and body boundary options as the uninstrumented
run. Check that `summary.json` reports `exact_pty_bytes` for both receivers at both
sizes on each multiplexer. Credit the ordinary candidate with its own native
delivery and treat the separate trace build as evidence of the complete byte
window for notification writes. Keep the trace build and raw input logs private
and disposable.
