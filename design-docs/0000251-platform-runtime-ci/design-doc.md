# Platform Runtime Abstractions and Native CI Coverage

**Status**: Aborted
**Progress**: 6/8 tasks complete
**Last Updated**: 2026-11-29

## Overview

Use Rust's Unix socket address constructor for runtime pathname preflight and retain the existing PTY and process ownership implementations. Evaluate whether Ubuntu can be the sole test runner for routine pull requests while retaining native macOS qualification for changes that can affect Darwin behavior and running the full macOS suite on `main`. Keep the current dual-host workflow until the qualification conditions are met.

## Success Criteria

- [x] Runtime path preflight accepts pathname sockets up to the existing native byte boundary, rejects an over-limit pathname or embedded NUL before creating runtime artifacts, and leaves valid runtime paths unchanged on both hosts.
- [x] The CI decision cites matched Ubuntu and macOS runs, accounts for every retained native contract, and records whether Ubuntu-only routine pull requests passed qualification.
- [x] Ubuntu runs the full suite on pull requests and pushes to `main`. Both hosts run Clippy, Ubuntu runs rustfmt, and macOS runs the full suite on pushes to `main`.
- [x] Native macOS qualification exercises group enumeration, exact process generation and zombie handling, real PTY operation and teardown, and a private Unix socket exchange. The current dual-host PR test check remains the fallback.

---

## Background

[CI](../../.github/workflows/ci.yml) runs `mise //:lint` and `mise //:test` on `ubuntu-latest` and `macos-15` for pull requests and pushes to `main`. The [mise test task](../../mise.toml) runs the `cafleet` binary's inline test harness, and CI sets `CARGO_PROFILE_TEST_OPT_LEVEL=1`. The [release workflow](../../.github/workflows/release.yml) cross-compiles Darwin artifacts on Ubuntu. That build checks compilation and linking, while native execution checks the behavior of Darwin's process, terminal and socket interfaces.

Ubuntu can exercise shared logic with real Linux primitives and use deterministic fixtures for CAFleet's control flow. Real Darwin behavior also appears in tests compiled on both hosts, so review system calls and integration paths alongside `#[cfg(target_os = "macos")]` when identifying tests that need macOS.

---

## Specification

### Socket pathname preflight

In `RuntimePaths::for_run` in [`src/runtime/artifacts.rs`](../../src/runtime/artifacts.rs), validate the assembled `control_socket: PathBuf` after checking the positive run ID and absolute canonical database path, before artifact creation. Reject an embedded NUL in the pathname bytes with `complete runtime socket path contains a NUL byte`. Then call `std::os::unix::net::SocketAddr::from_pathname(&control_socket)`, mapping its remaining pathname validation error to the existing public diagnostic `complete runtime socket path exceeds platform limit`. Both errors use the existing CAFleet application error type. The constructor owns the native capacity and reserves the terminating byte without opening a socket or touching the filesystem. Keep the `PathBuf`, database-adjacent namespace and socket filename. Record both diagnostics and the preflight timing in [SPEC.md](../../SPEC.md#runner-boundary-and-creation-transaction). [Rust API](https://doc.rust-lang.org/std/os/unix/net/struct.SocketAddr.html#method.from_pathname) · [Rust implementation](https://doc.rust-lang.org/src/std/os/unix/net/addr.rs.html#25-67)

Keep the `UnixListener` bind in [`src/runtime/service.rs`](../../src/runtime/service.rs) and `ControlClient`'s nonblocking `nix` connect in [`src/runtime/control.rs`](../../src/runtime/control.rs). Those paths still enforce endpoint ownership, mode and startup deadlines. Preflight validates address representation. The bind and connect still report filesystem and endpoint errors at execution time.

Extend the existing artifact path test to cover the exact boundary and one byte over on each host (103 and 104 bytes on macOS, 107 and 108 on Linux). Use a complete path ending in the production socket filename, an in-range multibyte pathname, and an otherwise valid path with a NUL. Assert the exact error message for each rejection and check that validation precedes runtime directory and socket creation. Keep a real bind, connect and request/reply test through the runtime control endpoint in both suites. Test paths under short canonical temporary roots so macOS's `/private/tmp` prefix is accounted for.

### PTY and process ownership

Keep `PtySession` on `portable-pty` for PTY allocation and child spawn, with CAFleet handling nonblocking I/O, resize, exit reporting and bounded teardown. Keep the native process implementations behind the existing `ProcessIdentity`, `ProcessObservations` and `ProcessTable` interfaces in [`src/runtime/process.rs`](../../src/runtime/process.rs). [portable-pty 0.9](https://docs.rs/portable-pty/0.9.0/portable_pty/)

| Host | Process identity and discovery |
|---|---|
| macOS | Keep Darwin `KERN_PROC_PID` for start time and state, `KERN_PROC_PGRP` for group enumeration, and the existing item-scoped `sysctl` wrapper. Keep the persisted `seconds:microseconds` identity and the existing `ps`-based process table used for ancestry discovery. |
| Linux | Keep the persisted `boot_id:start_ticks` identity from procfs, the existing procfs and `getpgid` group scan, and the procfs process table. |

Keep the representations in `member_runs` (`owner_pid` and `owner_start_identity`, with corresponding pairs for `runner` and `child`) and the control health reply's `runner` and `child` `ProcessIdentity` objects. Existing rows continue to compare against the same native values. Treat zombies as stopped, track live owned members through leader exit, and verify the pinned generation before signaling. Preserve the refusal on an unverified generation and the distinction between a vanished process and an inspection failure. `sysinfo::Process::start_time` returns whole epoch seconds, which can collapse separate lifetimes of a reused PID into one value. [sysinfo start time](https://docs.rs/sysinfo/latest/sysinfo/struct.Process.html#method.start_time) · [CAFleet process code](../../src/runtime/process.rs) · [Health reply validation](../../src/runtime/control.rs)

### What Ubuntu can verify

| Boundary | Coverage provided by the library or Ubuntu | CAFleet behavior to qualify on macOS |
|---|---|---|
| Unix sockets | Rust constructs native pathname addresses. Ubuntu verifies CAFleet path construction, error propagation and its own native boundary. | Darwin's pathname boundary and CAFleet's real bind, nonblocking connect, private endpoint checks and request/reply. |
| PTY | `portable-pty` supplies the native allocation and spawn interfaces. Ubuntu verifies shared session logic and Linux PTY integration. | CAFleet's nonblocking I/O, terminal mode restoration, resize, native exit and bounded cleanup with a descendant on a Darwin PTY. |
| Process inspection and teardown | Ubuntu verifies shared generation fencing and teardown decisions with fixtures, and exercises procfs and Linux groups. | Darwin process record decoding, group enumeration and precise identity, zombie handling, generation checks and cleanup. |
| Ancestry and Hermes settlement | Ubuntu exercises `SystemProcessTable::entry` through procfs and the Linux comparison against the registered start time. | `SystemProcessTable::entry` invokes `ps` on macOS. Run the existing `process_table_tests::system_table` cases for the live parent and argv and for a reaped child. Exercise Hermes `registered_process_running` with a live fixture PID and with the same PID after reaping. Darwin accepts a readable live identity independently of the Hermes Linux start-time field. |

A crate wrapping `sysctl` could own the FFI call and buffer management. CAFleet would still own the `KERN_PROC` selectors, record interpretation and the policy for identifying, tracking and signaling processes. Replacing that wrapper alone therefore leaves the Darwin qualification in place.

### CI decision

| Policy | Decision |
|---|---|
| Ubuntu-only test execution for routine PRs | **Conditional go.** Qualify the split below, then use Ubuntu for routine PR tests, require native macOS qualification before merging changes that affect the native contracts, and run full macOS tests on every push to `main`. Keep both full PR suites until qualification passes. |
| Darwin cross-target compilation from Ubuntu | Retain the current release cross-build. It checks compilation and linking of Darwin code. Native runs provide the execution evidence for the table above. |
| Drop all recurring native macOS execution | **No-go with the current abstractions.** Reconsider only when each Darwin-specific contract has a maintained owner and verifiable native evidence. For delegated contracts, demonstrate upstream native tests at the versions and targets CAFleet ships, with CAFleet tests for integration decisions and error handling. Any remaining CAFleet-specific Darwin behavior requires a repeatable native check tied to the relevant code or dependency changes. |

1. Use the current full checks to compare ten distinct PR test revisions over at least one week, including the socket change. Pair Ubuntu and macOS results by tested SHA. Record macOS-only failures and triage retries. Record whole macOS job time, cache status and the difference between macOS test completion and the last other required check to distinguish runner time from time until merge. [GitHub workflow job timing fields](https://docs.github.com/en/rest/actions/workflow-jobs#get-a-job-for-a-workflow-run)
2. On `macos-15`, confirm the full suite runs the process-group, ancestry, zombie and real PTY cases in `runtime::process::tests`. Confirm the Hermes live and reaped PID fixture, the pathname boundary test and the real endpoint checks. For the precision regression, start a child that remains alive while the test queries the raw `KERN_PROC_PID` record. Independently read its `p_starttime` seconds and microseconds from the validated record without using the production identity decoder. Require a nonzero microsecond value, retrying with a fresh child up to three total attempts if the value lands on an exact second. Assert both components in `member_runs.child_start_identity` and `HealthSnapshot.child.start_identity` match the raw record. Fail when the fixture is absent or the production identity drops the nonzero microseconds.
3. Replay the PR classification below over the paired sample. For every confirmed macOS-only regression, verify the proposed policy would run a native check on that revision and that the selected suite exposes the failure. An earlier regression classified as routine reveals a coverage gap even if a later fix or retry passes. Tighten the classification and repeat qualification if the policy misses a regression. Keep the full PR suites if a fixture, coverage result or failure remains unresolved.
4. If full macOS qualification is too costly for affected PRs, evaluate a focused `mise //:test-native-macos` task as an intermediate option. Use the current binary test harness with filters for the native cases above. Verify that every mandatory case actually runs. Compare full and focused jobs on the same SHA, runner image and comparable cache state. Use the focused job only if it preserves native coverage, explains any failures outside the selection, and reduces median whole-job time by at least 30 seconds and 20% across the matched runs. This is a proposed threshold. [libtest filters](https://doc.rust-lang.org/rustc/tests/index.html#filters)

### Required PR check if the split qualifies

Use `pull_request` targeting `main`, with `opened`, `synchronize` and `reopened`, plus `edited` to cover retargeting. This event covers fork PRs under the repository's existing workflow approval settings. Use the event's synthetic merge SHA for classification and for both test jobs. A new head commit requires a fresh result on its new merge SHA. Verify that branch protection requires the current result when the base branch changes as well. Include any extra runs needed to keep the branch up to date in the rollout decision. [GitHub pull request events](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#pull_request) · [Required checks](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-protected-branches/about-protected-branches#require-status-checks-before-merging)

On Ubuntu, classify the complete changed-path set between the merge commit's first parent and the tested merge SHA. Treat both paths in a rename as changed. For the first rollout, classify a PR as routine only if every changed file belongs to documentation that the runtime build and tests do not consume, initially `README.md` and content under `docs/docs/`. Classify other changes as affected. This includes shared runtime callers, the `ps` and Hermes paths, build inputs, dependency changes and runner settings. A classification failure fails the required check. Expand the routine set only after reviewing the new paths against the native contracts and repeating the baseline replay.

Keep the Ubuntu test check required. Make an always-run `macOS test policy` job the required PR check for the split. It succeeds for a routine revision when classification succeeds and the native test job is skipped. It succeeds for an affected revision when classification succeeds and the native test job passes on the same merge SHA. A failed, cancelled, skipped or missing native result for an affected revision leaves the PR unmergeable. Use the full native job for affected revisions unless the focused option qualifies. Demonstrate the check for a fork, a fresh commit after an earlier pass, and an affected PR with a missing or failed native result before removing the existing full macOS PR requirement. [GitHub job dependencies](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idneeds)

Keep the Linux test task and the local `mise //:lint` command. Share Clippy across both CI hosts and run rustfmt on Ubuntu. Verify that failures in the full macOS `main` job reach maintainers. Restore the full macOS PR job with its merge requirement if native premerge qualification becomes unreliable or a macOS regression reaches `main` through a policy gap. Keep the full macOS job on `main` in each policy.

---

## Implementation

> Task format: `- [x] Done task <!-- completed: 2026-02-13T14:30 -->`
> When completing a task, check the box and record the timestamp in the same edit.

### Step 1: Adopt standard-library pathname validation

- [x] Replace the conditional byte limit in `RuntimePaths::for_run` with the standard socket address constructor and document both public diagnostics in `SPEC.md`. <!-- completed: 2026-11-29T03:05 -->
- [x] Test native byte boundaries, multibyte paths, both diagnostics and early rejection, then run the runtime suites on Ubuntu and macOS. <!-- completed: 2026-11-29T03:15 -->

### Step 2: Qualify the split with full CI in place

- [x] Add the Darwin precision and Hermes live/reaped PID fixtures. Run the native coverage inventory, including the existing process-table cases, on `macos-15`. <!-- completed: 2026-11-29T03:15 -->
- [x] Replay the proposed classification against the matched full-suite runs. Record every macOS-only regression, whether the selected policy would catch it, runner time and the effect on PR check completion. <!-- completed: 2026-11-29T03:15 -->
- [ ] Trial the required PR check, including forks and failed or missing native results. If a focused job is needed, compare it against the full job using the native coverage and timing requirements. <!-- completed: -->
- [x] Update the CI lint commands to run Clippy on both hosts and rustfmt on Ubuntu, keeping the existing local lint command and check names. <!-- completed: 2026-11-29T03:01 -->

### Step 3: Decide from measurements and verify the workflow

- [x] Record the go/no-go decision with run links. Apply the qualifying policy or retain the full test command for both events. <!-- completed: 2026-11-29T03:09 -->
- [ ] Verify the chosen commands and merge checks on a routine PR, an affected PR and a push to `main`. For a changed PR policy, verify how to restore the previous required macOS check. <!-- completed: -->

## Implementation Evidence

### CI decision

Keep the full Ubuntu and macOS test suites for pull requests and pushes to `main`. The split did not qualify for rollout. The baseline contained macOS-only deadline failures and no routine revision, and `main` lacks an enforced required status check. [Example macOS-only failure](https://github.com/himkt/cafleet/actions/runs/46204865081) · [Candidate CI](https://github.com/himkt/cafleet/actions/runs/46218903706)

The [README-only PR #592](https://github.com/himkt/cafleet/pull/592) is a historical routine classification example. Its workflow predates the current dual-host matrix. The [README-only push to main](https://github.com/himkt/cafleet/actions/runs/45006934295) on November 22 ran full tests on both hosts and passed. The affected change merged in [PR #672](https://github.com/himkt/cafleet/pull/672). A routine PR running this exact workflow revision and the required merge checks remain unverified.

### Local checks

- The embedded-NUL test reproduced the missing preflight rejection before the implementation landed.
- The first Linux full-suite run passed 1,635 tests and failed the existing fleet-deletion elapsed-time assertion. The test starts its wall-clock measurement after spawning the fixture child. The run observed 221 ms against its 250 ms lower bound. A full rerun with `RUST_TEST_THREADS=8` passed 1,636 tests with 11 ignored.
- Rustfmt and all-target Clippy passed on Linux. Cross-target test type checking and all-target Clippy passed for `aarch64-apple-darwin`.

### Historical replay

Historical replay matched 14 distinct Rust PR test revisions from 2026-11-21 21:08:44 UTC through 2026-11-29 00:07:29 UTC. The sample includes the latest completed Rust run per UTC day, three additional recent revisions, the latest retried revision and the latest docs-branch revision among the 60 inspected runs. The November 24 Go rewrite run used a different test harness. Each pair checked out the same full SHA in both Actions logs, and GitHub Compare confirmed the first parent and changed paths for that merge SHA. Both names of each rename were included. Every sampled revision is affected under the proposed rule. The sample therefore gives no routine-case evidence or observed skipped-job savings.

| UTC date (2026) | CI run | Checked-out merge SHA | Ubuntu | macOS attempt 1 | macOS whole job (s) | macOS Cargo cache | macOS vs. latest sibling CI job (s) | Example affected path |
| --- | --- | --- | --- | --- | ---: | --- | ---: | --- |
| 11-29 | [46204865081](https://github.com/himkt/cafleet/actions/runs/46204865081) | `03675389045a57e604eb33efa64fe6653e95584e` | [pass](https://github.com/himkt/cafleet/actions/runs/46204865081/job/141165099004) | [fail](https://github.com/himkt/cafleet/actions/runs/46204865081/job/141165099050) | 231 | exact | +41 | `src/assets.rs` |
| 11-28 | [46190102931](https://github.com/himkt/cafleet/actions/runs/46190102931) | `542d27e54857655d28b1cd7680ccff39b7cc73a2` | [pass](https://github.com/himkt/cafleet/actions/runs/46190102931/job/141118715590) | [fail](https://github.com/himkt/cafleet/actions/runs/46190102931/job/141118715407) | 222 | exact | -49 | `.github/workflows/ci.yml` |
| 11-28 | [46190089631](https://github.com/himkt/cafleet/actions/runs/46190089631) | `b6e4263fff92510cb45d05574c43a3c714e076a7` | [pass](https://github.com/himkt/cafleet/actions/runs/46190089631/job/141118673681) | [fail](https://github.com/himkt/cafleet/actions/runs/46190089631/job/141118673779) | 296 | fallback | +1 | `Cargo.lock` |
| 11-28 | [46182909712](https://github.com/himkt/cafleet/actions/runs/46182909712) | `c669dc3666d5c2a18c818de7a5e868c4c5f990b4` | [pass](https://github.com/himkt/cafleet/actions/runs/46182909712/job/141096288390) | [pass](https://github.com/himkt/cafleet/actions/runs/46182909712/job/141096288331) | 314 | exact | +35 | `SPEC.md` |
| 11-28 | [46182470147](https://github.com/himkt/cafleet/actions/runs/46182470147) | `bdf24e14eb81b4ff273fced0eb439d6d01152cfc` | [pass](https://github.com/himkt/cafleet/actions/runs/46182470147/job/141094891862) | [pass](https://github.com/himkt/cafleet/actions/runs/46182470147/job/141094891654) | 348 | exact | +61 | `SPEC.md` |
| 11-27 | [46068468085](https://github.com/himkt/cafleet/actions/runs/46068468085) | `8010d3b8b6b462f5c5f7047dc71e5bd5d0c0baa0` | [pass](https://github.com/himkt/cafleet/actions/runs/46068468085/job/140739407887) | [pass](https://github.com/himkt/cafleet/actions/runs/46068468085/job/140739408164) | 308 | fallback | +80 | `Cargo.lock` |
| 11-27 | [46068384731](https://github.com/himkt/cafleet/actions/runs/46068384731) | `06f1b1dfc024aa40c2f2bcd1456c5b00d29d2ef4` | [pass](https://github.com/himkt/cafleet/actions/runs/46068384731/job/140739137123) | [fail](https://github.com/himkt/cafleet/actions/runs/46068384731/job/140739136756) | 341 | exact | +94 | `mise.toml` |
| 11-27 | [45994806639](https://github.com/himkt/cafleet/actions/runs/45994806639) | `880be2c0da8b752024933a8408fabd33a16f1784` | [pass](https://github.com/himkt/cafleet/actions/runs/45994806639/job/140491432936) | [pass](https://github.com/himkt/cafleet/actions/runs/45994806639/job/140491432876) | 242 | exact | +24 | `.claude/rules/code-quality.md` |
| 11-26 | [45896173003](https://github.com/himkt/cafleet/actions/runs/45896173003) | `024bbfd2828b5772e6ec7301ddb39c25f704652c` | [pass](https://github.com/himkt/cafleet/actions/runs/45896173003/job/140170505634) | [pass](https://github.com/himkt/cafleet/actions/runs/45896173003/job/140170505302) | 242 | exact | +55 | `docs/package.json` |
| 11-25 | [45701932264](https://github.com/himkt/cafleet/actions/runs/45701932264) | `8d674357cb3c2ecab4f383e28861e8b70e011bfc` | [pass](https://github.com/himkt/cafleet/actions/runs/45701932264/job/139513990421) | [pass](https://github.com/himkt/cafleet/actions/runs/45701932264/job/139513988214) | 231 | exact | +41 | `.github/workflows/bump.yml` |
| 11-24 | [45488314002](https://github.com/himkt/cafleet/actions/runs/45488314002) | `29eebb1ae97bae945e052fb0c13bf913eb3b689c` | [pass](https://github.com/himkt/cafleet/actions/runs/45488314002/job/138779543750) | [pass](https://github.com/himkt/cafleet/actions/runs/45488314002/job/138779543614) | 392 | exact | +163 | `mise.toml` |
| 11-23 | [45285486414](https://github.com/himkt/cafleet/actions/runs/45285486414) | `c072b261144e9688fb20d6004d8861e34cdb5a78` | [pass](https://github.com/himkt/cafleet/actions/runs/45285486414/job/138080601335) | [pass](https://github.com/himkt/cafleet/actions/runs/45285486414/job/138080601500) | 279 | fallback | +77 | `.bumpversion.toml` |
| 11-22 | [45070488166](https://github.com/himkt/cafleet/actions/runs/45070488166) | `5bc9060e12b8526cb98c68f58d4064809663fd3d` | [pass](https://github.com/himkt/cafleet/actions/runs/45070488166/job/137356114805) | [pass](https://github.com/himkt/cafleet/actions/runs/45070488166/job/137356115044) | 195 | fallback | +19 | `Cargo.lock` |
| 11-21 | [44949987216](https://github.com/himkt/cafleet/actions/runs/44949987216) | `918cb6e2be902fef6180160aca5556deeb3f88d2` | [pass](https://github.com/himkt/cafleet/actions/runs/44949987216/job/136985578576) | [pass](https://github.com/himkt/cafleet/actions/runs/44949987216/job/136985578610) | 141 | exact | -12 | `docs/package.json` |

Whole-job time is job completion minus job start. The signed delta compares completion with the latest of the two lint jobs and Ubuntu test in the same attempt. `main` has no required status checks, so this is a CI completion proxy. The macOS job median was 260.5 seconds (141–392), with a median delta of +41 seconds (−49 to +163). Twelve macOS jobs finished last. Cache status compares the requested Cargo key with the restored key.

The four macOS-only PR failures all reported `runtime::service::tests::director_sweep::sweep_thread::stop_and_join_returns_by_the_shutdown_deadline_with_the_in_flight_attempt_clipped`, with deadline overruns of 283.319 ms, 293.702 ms, 345.818 ms and 360.208 ms, respectively, in descending date order. The `mise.toml` revision passed a [same-SHA macOS retry](https://github.com/himkt/cafleet/actions/runs/46068384731/job/140801975986) in 235 seconds, 3h16m42s after its first failure completed. These are observed macOS-only failures, with intermittent behavior shown by the retry and regression attribution open. The proposed classifier would select the full macOS suite for all four, and the historical full suite exposed the failures. A focused suite would need to demonstrate detection of this test. Keep both full PR jobs while the deadline failures are investigated.

The [historical macOS full-suite job](https://github.com/himkt/cafleet/actions/runs/46182909712/job/141096288331) on `macos-15-arm64` reported 1,636 passed, zero failed and 11 ignored. Passing cases included `kern_proc_pgrp_lists_a_spawned_group_leader_and_then_nothing`, both live and reaped `process_table_tests::system_table::entry_for_*` cases, process-generation matching and unreaped zombie liveness, real PTY I/O, mode restoration, resize, exit and descendant teardown, existing pathname-length rejection, and the actual health-client and service-input exchanges on private Unix sockets. The draft PR evidence below covers the candidate-specific cases.

### Candidate GitHub Actions runs

Candidate [draft PR 672](https://github.com/himkt/cafleet/pull/672), [CI run 46218903706](https://github.com/himkt/cafleet/actions/runs/46218903706), attempt 1. Both test job checkout logs report merge SHA `8941795fceade231331d7bff25d2d015991f74ea`, with candidate head `33eef3a3749834f4315aaffe39ec7144ff012702` and first parent `1707a30a6b79f16e1bc7b4141f8efc7be2a553ae`. The first-parent diff contains workflow and runtime files, so the proposed classifier would require the full native job. This gives a 15th matched revision and includes the socket change.

| Job | Suite result | Whole job | Test step | Rust harness | Cargo cache |
| --- | --- | ---: | ---: | ---: | --- |
| [Ubuntu 26.04](https://github.com/himkt/cafleet/actions/runs/46218903706/job/141209044126) | Pass, 1,636 passed, 11 ignored | 179 s | 118 s | 43.81 s | Exact, requested and restored `Linux-cargo-test-bdbe29d964abc55b17697c6f49259e34cb948bcb4da57a2a6e714c5f11304b9a` |
| [macOS 15 arm64, image 20261123.0558.1](https://github.com/himkt/cafleet/actions/runs/46218903706/job/141209043912) | Fail, 1,634 passed, 1 failed, 11 ignored | 354 s | 316 s | 164.06 s | Fallback, requested `macOS-cargo-test-bdbe29d964abc55b17697c6f49259e34cb948bcb4da57a2a6e714c5f11304b9a`, restored `macOS-cargo-test-2a1a41b0e850504fe074a53448d81e77fb66409bd689e29b50a2d62f1591f750` |

macOS finished 176 seconds after the latest sibling CI job, Ubuntu test. Both Clippy jobs and Ubuntu rustfmt passed. All mandatory macOS cases ran and passed, including exact 103-byte ASCII and multibyte acceptance, 104-byte and embedded NUL rejection before artifact creation, private socket request/reply, the independently decoded nonzero Darwin microseconds in the stored and health-reply identities, and the Hermes live and reaped PID fixture. Ubuntu also passed its pathname boundary, NUL, private socket and Hermes cases.

| macOS test name from Actions output | Result |
| --- | --- |
| `coding_agent::hermes::tests::settlement::pane_host_checks_the_same_registered_pid_live_and_reaped` | pass |
| `runtime::artifacts::tests::runner_artifact_paths_reject_nul_before_creation` | pass |
| `runtime::artifacts::tests::runner_artifact_paths_validate_complete_socket_length_before_creation` | pass |
| `runtime::control::tests::control_codec_tests::runner_review_actual_health_client_uses_framing_and_validates_reply_versions` | pass |
| `runtime::observation::native_capture::verification::tests::runner_collector_common_service_arms_on_actual_resize_and_preserves_trigger_geometry_and_sequence` | pass |
| `runtime::process::tests::mechanisms_tests::runner_real_pty_child_receives_the_forwarded_config_location` | pass |
| `runtime::process::tests::mechanisms_tests::runner_real_pty_prepares_without_a_child_and_spawns_literal_argv_cwd_and_environment_once` | pass |
| `runtime::process::tests::mechanisms_tests::runner_real_pty_retains_the_numeric_native_signal_exit` | pass |
| `runtime::process::tests::mechanisms_tests::runner_real_raw_terminal_guard_restores_only_its_owned_fixture_terminal` | pass |
| `runtime::process::tests::process_group_tests::kern_proc_pgrp_lists_a_spawned_group_leader_and_then_nothing` | pass |
| `runtime::process::tests::process_table_tests::system_table::entry_for_a_reaped_child_is_none` | pass |
| `runtime::process::tests::process_table_tests::system_table::entry_for_its_own_pid_reads_the_parent_and_a_non_empty_argv` | pass |
| `runtime::process::tests::mechanisms_tests::runner_real_shutdown_closes_a_slave_retaining_descendant_and_preserves_the_native_zero_exit` | pass |
| `runtime::process::tests::zombie_liveness::a_process_with_its_recorded_identity_is_alive_only_as_that_generation` | pass |
| `runtime::process::tests::mechanisms_tests::runner_real_shutdown_kills_and_reaps_a_term_ignoring_owned_child_within_the_shared_deadline` | pass |
| `runtime::process::tests::zombie_liveness::an_unreaped_zombie_keeps_its_identity_but_is_not_alive` | pass |
| `runtime::process::tests::zombie_liveness::recovery_still_refuses_a_live_group_member_it_cannot_anchor` | pass |
| `runtime::process::tests::zombie_liveness::recovery_completes_for_a_zombie_child_alone_in_its_group` | pass |
| `runtime::process::tests::zombie_liveness::recovery_counts_only_non_zombie_members_of_a_reaped_child_group` | pass |
| `runtime::service::tests::control_service::control_client_exchanges_health_over_the_private_runner_socket` | pass |
| `runtime::service::tests::control_service::darwin_child_start_identity_preserves_raw_timeval_precision` | pass |
| `runtime::service::tests::input_service::service_input_socket_submission_persists_typed_outcome_and_matching_key_never_replays` | pass |

The sole macOS failure in attempt 1 was `runtime::service::tests::preview_sweep::an_unverified_run_stamps_an_uncertain_preview_before_publishing_it_and_never_retypes_it`. It reported `UnexpectedEof` at `src/runtime/service.rs:3533:18` while reading a reply, then a cleanup deadline assertion at `src/runtime/service.rs:3984:17`. The historical sweep-thread deadline test passed in this attempt.

The [macOS rerun](https://github.com/himkt/cafleet/actions/runs/46218903706/job/141210637719) used the same merge SHA and fallback Cargo cache. It finished in 268 seconds and reported 1,634 passed, one failed and 11 ignored. The preview test passed. The previously observed `stop_and_join_returns_by_the_shutdown_deadline_with_the_in_flight_attempt_clipped` test failed after joining 254.228 ms past the shutdown deadline. The proposed classifier selects the full native job for this candidate and would expose either failure.

Independent review approved the dual-host fallback. Two attempts on the initial revision each exposed a different runtime test failure.

Commit `4658c77f` skips the Director sweep thread's idle wait after an acknowledged shutdown. Its virtual-clock regression test reproduced a 100 ms deadline overrun before the fix. A single regression test now verifies the exact clipped capture timeout and join deadline. The preview regression uses the virtual runner and checks that the stamp exists when storage publishes the uncertain result, then verifies that clearing the interaction does not retype the preview. The local Linux suite passed 1,635 tests with 11 ignored. [Follow-up CI](https://github.com/himkt/cafleet/actions/runs/46220390298)

Follow-up CI tested merge revision `73cf9f5` on both hosts. Ubuntu passed 1,635 tests with 11 ignored in a 169-second job. macOS passed 1,634 tests with 11 ignored in a 276-second job, including both corrected regression tests and the Darwin precision and Hermes fixtures. Both lint jobs passed. The full-suite result verifies the fallback on the affected PR. The rollout decision still depends on the outstanding required-check trial and routine PR evidence.

### Merge enforcement and main

GitHub's `GET /repos/himkt/cafleet/rules/branches/main` reports Copilot review, deletion protection and non-fast-forward protection. The legacy branch-protection endpoint returns HTTP 404 and the branch reports an empty required-check list with enforcement `off`.

The fork workflow approval policy is `first_time_contributors`. The rollout trial still needs to cover forks, fresh commits, base changes, and missing or failed native results under an enforced required check. [The baseline push to main](https://github.com/himkt/cafleet/actions/runs/46205716676/job/141167818801) ran the full macOS job and exposed failures in sweep deadlines and fleet-change recovery. Maintainer receipt of the failure notification remains unverified.

The [push to main for merge commit `19adc861`](https://github.com/himkt/cafleet/actions/runs/46220992647) ran the four expected jobs. Both lint jobs and the Ubuntu suite passed. The first macOS execution passed both corrected regression tests and failed `live_receipt_cli_reconciles_real_exec_history_and_preserves_repeat_evidence` with a missing value at `src/cli/runtime.rs:377`. A macOS retry was requested on the same commit. The [documentation build and deployment](https://github.com/himkt/cafleet/actions/runs/46220992620) passed.

## Changelog

| Date | Changes |
|------|---------|
| 2026-11-29 | User decision: end the Ubuntu-only PR qualification effort. The merged pathname preflight and full Ubuntu and macOS CI remain in effect. |
