# Pi codemode traffic benchmark

Run from the repository root using Python 3.10+ and the pinned Pi 1.12.0 fixture. If the fixture is missing, install it with `npm ci --prefix tests/offline`.

```sh
python3 tests/codemode_eval.py --mode direct --mode on --out target/orbita-rechallenge/offline-control
```

Both arms load `assets/pi-tools.ts` with the same synthetic workflow settings, no evidence tools and a 64-call session budget. Orbita registers Code Mode in both. Read-only access is a benchmark control. Pi's `--tools` and the test measurement extension select `read` for `direct` and `read,codemode` for `on`. The extension applies these sets after Orbita's session start hook. Pi starts with `--no-extensions` and explicitly loads the adapter and a measurement extension. Both arms restrict reads to generated filenames, replace Pi's local documentation paths and cwd in the prompt, and disable MCP, session persistence, project trust, context, skills, templates and themes.

The default provider is an isolated OpenAI-compatible loopback server. It scripts direct calls in one batch whenever paths are known, and scripts one JavaScript call in `on`. It derives its answer from actual tool results, including following paths returned by earlier reads. Pi executes all tools. The harness checks tool exposure, nested read counts, request sizes, turn counts, tool traffic and exact output against the generated files. A mismatch fails the run. Scripted choices and local timings cannot predict a model's decisions, billing or latency.

| Case | Work | Direct batches |
| --- | --- | --- |
| `simple` | Read one short label | 1 |
| `fan-in` | Extract matching IDs from 12 files of 250 rows | 1 |
| `dependent` | Read the start file, follow its index, filter three selected files | 3 |
| `needs-all` | Copy four files in order without dropping lines | 1 |

## Repeated A/B trials

```sh
python3 -B tests/test_codemode_eval.py -v
python3 tests/codemode_eval.py --rounds 4 --seed 712 --out target/orbita-rechallenge/offline-712
```

Each round runs both arms against the same files in separate temporary workspaces. Starting with `--seed` (default 0 for multiple rounds), each round increments the seed. The seed and case determine label text, list entries, score offsets, notes, index filename and selected parts. Compare `fixture_sha256`, `prompt_sha256` and `expected_sha256` within each pair. The seed controls the data only. Unseeded single trials keep the original fixtures and specified order.

Use at least three rounds for a repeated experiment. The initial `--mode` order reverses on alternate rounds and alternate cases. Even round counts balance AB and BA exactly per case. Odd counts differ by one per case. Use the two default modes for paired comparisons.

## Optional live comparison

This command sends synthetic tasks to a configured provider and may incur charges. It uses the existing Pi CLI and its normal authentication. The model chooses its calls freely. The `on` arm still offers direct reads. `--thinking low` is set explicitly. Use a model with sufficient input context for the full fan-in case.

```sh
python3 tests/codemode_eval.py --live magpie/codex/gpt-6.3-astra \
  --case dependent --mode on --mode direct --out target/orbita-integrated/bench/live-1
```

For a balanced live run with the current adapter, use

```sh
python3 tests/codemode_eval.py --live magpie/codex/gpt-6.3-astra \
  --rounds 4 --seed 712 --adapter assets/pi-tools.ts \
  --out target/orbita-rechallenge/live-712
```

Repeat `--case` to choose a subset. Omit `--rounds` and specify `--seed 713 --mode on --mode direct` for one independent BA pair. Parallel processes must have distinct output directories. Concurrent runs can affect latency and rate limits. To compare revisions, point `--adapter` at a saved self-contained `pi-tools.ts` and hold case, seed, model and order constant. The runner reads the selected source once per invocation and loads its unchanged bytes in each temporary workspace. Record the source separately if it may change between invocations.

Use a fresh `--out` for each experiment. Default roots are `target/orbita-integrated/bench/loopback` and `target/orbita-integrated/bench/live`. The original unseeded default command can reuse its default directory. Each completed trial writes `[round-N/]<case>/<mode>/metrics.json` and refreshes `summary.json` atomically. Run the identical command with `--resume` to retain completed records including failures and fill missing ones. It checks the configuration, runner and adapter digests, record identity and checksum. An interrupted trial without a saved record runs again and may incur a second charge. A nonzero exit after all trials flags any failed sample. The output lock requires a POSIX system.

Read `planned` alongside `runs` for interrupted experiments. `by_case` gives counts, failure reasons and medians over **all available measurements**, including partial failures. Each metric reports its own sample count. `pairs` compares direct and on by case and seed. A regression means direct passed and on failed, including execution or instrumentation failures. Inspect `error` before attributing a failure to model quality. Only pairs with both arms correct have `on_minus_direct` deltas. Positive values indicate an increase. Check both orders separately for cache or ordering effects. A small sample describes those trials only.

## Reading results

- Loopback saves every complete HTTP request body as `*.request.json` and the streamed replies as `*.response.sse`. `initial_bytes` includes the prompt, tool definitions and envelope. `incremental_bytes` is final minus initial request size. `cumulative_bytes` sums every request including repeated history. Per-turn system and schema sizes are compact JSON component sizes. Responses are excluded from request totals.
- `payload_bytes` measures compact UTF-8 JSON in Pi's provider hook per request. Loopback checks these against received byte counts. Live mode retains only sizes and aggregate metadata, without raw prompts, provider headers or responses. Provider retries and transformations can change actual network traffic. `reported_usage` is Pi's usage record and can be absent or zero. No bytes-to-tokens conversion is used.
- `tool_result_fresh_bytes` counts new top-level `toolResult` text per assistant turn, joining text blocks with a newline. `tool_result_history_bytes` counts all prior results at each turn. Their sums are `tool_result_total_bytes` and `tool_result_cumulative_bytes`. These history counts assume full replay. Live compaction or provider caching can change what is actually transmitted. `calls` lists model-issued tools. `nested_count` counts child executions separately.
- `wall_ms` includes CLI startup through exit. Loopback `turnaround_ms` measures from sending a tool-call reply to receipt of the next complete request. This includes Pi processing, execution and local transport. The first turn has no turnaround. Compare repeated trials before drawing timing conclusions.
- `correct` requires successful completion, valid instrumentation and an exact answer after trimming outer newlines. Both SHA-256 hashes are retained. `missing_lines` and `extra_lines` count line differences including repetitions, ignoring order. Reordering still fails the exact comparison.
- `read_count` includes all top-level and nested read starts. `missing_read_args` counts starts without an argument object or a nonempty path. Optional offset and limit may be absent. `validated_reads` counts calls that reach the measurement hook after Pi validation and match the fixture allowlist. These may still fail downstream. `repeated_paths` counts subsequent reads of a file regardless of range. `duplicate_reads` counts subsequent calls with the same path, normalized starting line and requested limit. Pi removes optional nulls and coerces numeric strings. Offset defaults to 1 and is clamped to at least 1. A specific limit remains distinct from an omitted limit even if both return the same content. The hook keeps keys in memory and logs only repeat flags. Older records without `validated_reads` can undercount duplicates and should be kept separate.
- `nested_errors` counts failed child executions separately from top-level `tool_errors`. `request_at_ms` records provider hook timestamps in Unix milliseconds. `usage` sums reported input, output, cache reads, cache writes and total tokens across completed assistant messages, leaving incomplete fields null. A zero can reflect unavailable provider telemetry. Failure records may contain only partial metrics.
