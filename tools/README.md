# Native paired measurement

Use Python 3.9 or later and an isolated trial for each arm. Record setup and delivery evidence locally. Collect the remaining counters from the disposable frontend or provider telemetry and the required oracles from independently observed behavior. Normalize these originals into the allowlisted JSON below. Keep commands, prompts, provider payloads, terminal captures, paths, account information and raw logs in private storage.

## Declare the comparison

Before launching, save a JSON plan with `version: 1` and a `cells` array. Each cell names `backend`, `mux`, `role`, `pairs`, `match_sha256`, `target` and `zero_on`. Use at least five pairs for each cell in each cache stratum. Take allowed values and counter names from `tools/score-native.py`.

Set the target to the lower-is-better metric under test. Set `zero_on` to include `idle_calls` for idle wake optimization and `ordinary_fetch_calls` for eligible automatic lookup. Oversize fetches have a separate counter. For comparisons without a zero-call requirement, use an empty array.

Hash the private comparison manifest for `match_sha256`. Include source and executable identity, exact frontend and multiplexer versions, resolved model and effort, role, native permission and configuration, terminal geometry, scenario and fixture revision, and every prerequisite switch. Record the measured capability and its two settings while keeping treatment-independent inputs identical. A revised comparison uses a fresh predeclared plan.

## Normalize observations

The observation JSON has `plan_sha256` for the exact plan file bytes, `gates` and `traces`. Gates use the keys in `GATES`. Each gate and oracle uses the shape `{"status":"pass","evidence_sha256":"..."}`. Statuses come from `VERDICTS`. Use a SHA-256 of the private supporting evidence. A missing blocked, failed or unavailable attestation can use null. Record every executed or blocked arm. A missing arm also blocks the score.

Each trace has these fields.

- `cell` is the one-based plan index. Use `stratum` from `STRATA` after verifying the observed cache state, and a one-based `pair` within that stratum.
- `arm` is `off` or `on`. `order` records observed execution order within the pair. Run off first on odd pairs and on first on even pairs. Keep repeated attempts for an arm together.
- `match_sha256` is the independently verified digest of the comparison manifest. `evidence_sha256` is the digest of that arm's unique original trace bundle.
- `oracles` maps each key in `ORACLES` to a verdict and reference. Check correct output and role behavior, safety, liveness and the predeclared latency budget before recording a pass.
- `attempts` contains one row per attempt, including failures. Each row has `status` of `accepted`, `failed` or `blocked` and a `counters` object with every entry in `COUNTERS`. Use null for an unavailable counter and zero only when the evidence establishes zero.

Count UTF-8 bytes and Unicode characters separately. Include cached input in gross input and model reasoning in output when reported. Apply the design's startup and idle windows. Sum startup input through the ready-sending request inclusive. Capture first and ready request input separately so the scorer can derive the startup increment. Provider records outside those windows contribute only to the applicable total counters.

## Score and export

```sh
mise //:score-native /path/to/plan.json /path/to/observations.json
```

The scorer emits a deterministic JSON report with SHA-256s of the inputs, separate reports for cold and warm strata, attempt counts, per-accepted-task costs and paired off-minus-on deltas with median, range and sample count. Costs include measured work from unsuccessful attempts. The target must improve at the median and in at least 80% of planned pairs. Required zero counters, all oracles, both cache strata and the external release gates must pass before promotion. Exit 0 means the supplied plan passed, exit 1 means the report has a blocked comparison or gate, and exit 2 means input validation failed.

The scorer checks the declared comparison and attestation references. Use the corresponding private originals to verify every attestation before release. Export the sanitized report through the authorized workflow.
