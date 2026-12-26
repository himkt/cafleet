---
name: cafleet-screen-refresh
description: >-
  Record and recheck CAFleet native terminal screens across installed coding
  agents and multiplexers. Use for a batch recording refresh, a frontend
  upgrade, a missing approval or question, or drift in composer or inbox
  delivery. Maintainer-invoked only.
---

# CAFleet screen refresh

Use real installed clients and the checkout's release binary. A loopback provider
supplies deterministic tool calls. Each case has its own home, scratch files,
database and multiplexer server. This checks native rendering and CAFleet's
response to it. Provider behavior and model quality are outside the measurement.

## Plan and run

1. From the checkout root read [the recording procedure](../../../docs/docs/contributing.md#native-screen-recording),
   [the backend contracts](../../../spec/SPEC.md#67-coding-agent-backends) and
   [the replay contract](../../../spec/SPEC.md#93-detection-conformance).
   Compare the backend files under `assets/conformance/screens/` and their
   citations with the registered behaviors. Identify the installed frontend
   versions and any Director version gates before interpreting failures.
2. Run `mise //:build`. On macOS with Python 3.9+, the native CLIs, tmux
   and herdr on PATH, run the command below. Use a new results directory
   for each attempt. The runner uses a local HTTP provider, dummy credentials
   and a rejecting proxy. It needs local sockets, PTYs and process inspection.
   It performs real operations on disposable markers, including one-request
   permission answers. Keep any existing user fleets and installed assets intact.

   ```sh
   python3 .claude/skills/cafleet-screen-refresh/record.py --results researches/screens-first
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
   clearance. Compare each compact event reference with its full inbox row.
   Exercise prompt and native exec independently. Check Member and Director inbox
   boundaries and reassembly one scalar above the measured limit. For each supported
   question and permission layout, compare the visible form, durable opening,
   associated inbox message and inspection. Exercise allow and deny on separate
   requests and verify the specific result, file effect, closure and queued
   follow-up. Inspect split and zoomed panes and repeat narrow, wrapped, resized
   and obscured cases where relevant. Distinguish live, replay-only, unavailable
   and unsupported cases. Preserve gaps explicitly when a form cannot be induced.
5. With a requested fix, update the owning Lean contracts and affected guide
   and documentation links first. Check the minimum Director version and live
   editor independently. Preserve
   earlier layouts. Add reviewed native screens with independent expected
   observations, styles, geometry and masks under the owning backend, cite the
   applicable subjects, and put adversarial variants in inline Rust tests.
   Use the original capture as evidence. Never derive the expected answer from
   the detector under test. Rerun affected cases on the rebuilt binary.
6. Run `mise //:proof`, `mise //:test`, `mise //:lint` and `mise //:typecheck`, plus
   `mise //docs:build` for site changes. Report the date, versions, build,
   per-multiplexer results, gaps and artifact locations. A passed replay
   establishes coverage of the recorded layout only.
