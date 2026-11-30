# metro verification harness

A layared, CLI-only test harness. It grades any `metro` binary — including a
candidate implementation that shares nothing but the public command line — and
separates *missing features* from *dangerous behaviour* (data loss, repository
corruption, path traversal).

```sh
# run the line-model suite against a binary
python3 verify/run.py run --spec v0.2-line --bin target/release/metro --out out/

# list scenarios and weights
python3 verify/run.py list --spec v0.2-line

# assemble a standalone test kit (tests only, no reference implementation)
python3 verify/run.py kit --spec v0.2-line --out dist/v0.2-line-tests
```

Requirements: Python 3.9+ (stdlib only). `strace` enables the syscall/crash
layers; on platforms without it those layers are skipped and their weight is
redistributed, so the suite still runs on Windows.

## Layers

| layer | what it answers | disposition |
|---|---|---|
| L0 | binary contract: help, version, usage errors, JSON errors | cheap, always on |
| L1 | behaviour: base commands, line lifecycle, change, tag, close, end, `--line` | proportional per group |
| L2 | adversarial input and data safety: names, traversal, dirty worktrees, central protection | **critical checks cap the score** |
| L3 | invariants: `fsck`, stable `status`, content oracle, idempotent checkout | implementation-independent |
| L4 | crash: `SIGKILL` at rename boundaries, `EIO` on fsync | needs `strace` |

A scenario that cannot run (missing capability) is skipped, not failed, and its
weight is removed from the denominator. A scenario that raises is recorded as a
zero for its whole group, so a half-implemented feature cannot earn partial
credit by crashing the spec.

## Scoring

* Every scenario has a weight; a check inside it is worth `weight / checks`.
* A **critical** failure (data loss, repository corruption, path traversal)
  caps the total at **55 / 100**. The report lists the critical checks.
* JSON is required by the spec for `line`/`change`/`end`/`tag` output; text-only
  output still runs (the harness falls back to parsing), but the JSON checks
  fail.

## Headshot-Exam (fatal questions)

`headshot=True` marks a fatal question. This is separate from the normal pass
line and from the critical-score cap:

* 15 or more headshot questions: `ceil(total / 5)` failures fail the whole exam.
* fewer than 15: 2 failures fail the whole exam.

Skipped questions do not count. A triggered exam fails `run.py` and the CI run
regardless of the normal score. See `docs/HEADSHOT-EXAM.md`.

Current specs:

| spec | checks | points | pass line | purpose |
|---|---:|---:|---:|---|
| `v0.1-base` | 263 | 100 | 90 | v0.1 commands and worktree semantics |
| `v0.2-line` | 734 | 100 | 90 | the line-model task (candidate grading) |
| `v0.2-line-extreme` | 526 | 500 | 475 | hard gate: crash boundaries, concurrency, adversarial, scaling |
| `v0.2.5-signing` | 58 | 100 | 90 | commit signatures, keys and policy |
| `v0.3-storage` | 182 | 100 | 90 | pack / GC roots / corruption / crash / chunking |
| `v0.3-merge` | 37 | 100 | 90 | three-way merge, conflicts and abort |
| `v0.3-remote` | 29 | 100 | 90 | fetch / push / pull / clone over SSH and file（remote CLI 有効） |
| `v0.3-reset` | 24 | 100 | 90 | `reset --hard` and crash recovery |
| `v0.3-view` | 39 | 100 | 90 | sparse views and immutable pins |
| `v0.3-package` | 55 | 100 | 90 | signed `.maps` install, trust, dependencies and registry |
| `v0.3-addon` | 67 | 100 | 90 | `addon run`, Timetable lifecycle, MetroAPI read-only, permissions, capability grant, repo.apply / rollback and worktree guards（node 必須。CI 追加は node を持つ環境で） |
| `v0.3-official` | 40 | 100 | 90 | official key / allowlist / platform / device revoke / official `repo.commit`（debug override） |

The extreme gate is hard but not rigged: every check is an observable
behaviour or invariant, and the reference implementation scores 500/500. There
is no reserved, capped or unreachable score. Our CI runs eleven specs with
`--strict` (every v0.3 spec including `v0.3-remote`), plus `v0.3-official` with
the debug-only official override.

## Self-test (grader sensitivity)

A grader that always answers 100 is useless. `selftest` runs the suite against
the reference binary and against mutant shims that re-introduce known defects
(tag traversal, central close/end, ignored `--from`, leaked `--line`, missing
dirty check, unvalidated names). Every mutant must lose its designated checks.

```sh
python3 verify/selftest/run_selftest.py \
    --bin /path/to/reference/metro \
    --baseline /path/to/v0.1/metro     # optional
```

The shims live in `selftest/shim.py`; they forward to the real binary and apply
one mutation, so no rebuild is needed.

## Outputs

`--out DIR` contains:

| file | contents |
|---|---|
| `report.md` | score, layer/group tables, failed checks, skipped checks |
| `results.json` | machine-readable results (all checks) |
| `results.tsv` | `scenario / check / status / critical / detail` |
| `work/transcript.jsonl` | every CLI invocation (argv, exit, time, output head) |
| `work/scenarios/<id>/` | repositories left in their final state |
| `work/diagnostics/<id>/` | per-failure snapshots and failed command details |

The transcript makes any failure reproducible: re-run the recorded argv in the
recorded `cwd`.

## Adding a version

Create `specs/vX_Y_name.py` with a `SPEC = Spec(...)` and `@SPEC.scenario(...)`
functions, then add it to `SPEC_MODULES` in `mverify/runner.py`. Checks use
`ctx.ok/bad/eq/contains/file/...`; each records one named result. Prefer many
small checks over one large one: the score is proportional per group.

## Design notes

* Only the public CLI is used; no `.metro` internals are required except
  `.metro/current` (which is part of the task contract).
* Checks assert **observable behaviour**, not file layout: `tag` may live in
  `refs/tags` or elsewhere as long as it is listed, survives a restart and is
  validated.
* JSON is parsed with a text fallback so a text-only implementation is still
  graded, rather than erroring the scenario.
* The crash layer kills at *syscall boundaries* (`strace -e inject=rename:signal=KILL`),
  which works for any implementation, not only ours.
