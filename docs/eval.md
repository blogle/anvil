# Anvil Eval — the internal comparative instrument

`anvil-eval` is the opt-in, eval-only harness for making strategy, prompt,
model, and gap-handling decisions with evidence instead of vibes (spec §6 as
amended; board: ANVIL-102, Phase A of the effectiveness roadmap). It drives
the **production** engine, strategy, prompts, store, budgets, gaps, sandbox
signal path, and Podman/OpenCode runtime against pinned SWE-bench-Live
fixtures — with GitHub replaced by an isolated local-git `Forge` per
rollout. It is never a routine CI gate, and its results are **internal
comparisons** over a public dataset: no uncontaminated or leaderboard
claims. Production commissions keep GitHub PRs (N1/N5/N6 untouched).

## Shape

One rollout = one task x one configuration, in its own scratch directory
(own `anvil.db`, own workspace roots, own bare remote — operator-local state
under `~/.local/state/anvil/` and `.env` are never touched):

```
<rollout>/
├── anvil.db                  the scratch store (campaign seeded by the runner)
├── state/workspaces/<slug>/  the agent sandbox's mount:
│   ├── remote.git            the isolated bare remote (in-container: /workspace/remote.git)
│   └── repo/                 the agent's checkout (cloned by the sandbox entrypoint)
├── verify/                   the runner's clean checkouts + grading envs (outside the mount)
├── check-results.json        public-check results, keyed by commit SHA
├── patch.diff                the frozen final patch
└── result.json               the rollout record
```

The loop the agent experiences is the real one: hierarchical prompt,
obligations from the issue statement, `anvilctl done`/`report`/`attention`,
turn/token budgets, gap reprompts, escalation — converging on the declared
public checks, which the runner verifies in a clean container against the
exact pushed SHA (a new push is a new SHA and therefore a fresh
verification; missing, stale, or timed-out results can never read as
green). After the rollout stops (needs-review / escalated / failed /
cancelled / deadline), the final SHA is frozen and graded **once** by the
independent hidden-test harness in a fresh, credential-less environment.
Hidden results never feed the loop; public green with hidden red is a
valid, recorded outcome; no-patch rollouts are recorded explicitly.

## Fixtures

`eval/fixtures/<instance-id>/` pins one SWE-bench-Live task:

| File | Content |
| --- | --- |
| `manifest.json` | dataset revision, instance id, upstream repo, base SHA, target ref, declared public checks, grader command + timeout and private-file digests |
| `issue.md` | the verbatim problem statement (becomes the commission spec) |
| `env/flake.nix` + `env/flake.lock` | the environment setup, excluded from the graded patch |
| `eval/private/<instance-id>/gold.patch` | curator-only gold solution (gitignored, outside tracked Nix inputs) |
| `eval/private/<instance-id>/hidden-tests.patch` | curator-only hidden tests (gitignored, outside tracked Nix inputs) |

The issue statement is inserted verbatim as the durable obligation. Curator
annotations derived from gold must not become prompt content.

Import private material from a row exported from the pinned dataset revision:

```sh
anvil-eval import-private --fixture eval/fixtures/<instance-id> --row <row.json>
```

For the checked-in suite, the curation script downloads the revision-pinned
parquet splits, extracts the six rows, and checks their patch digests:

```sh
nix develop -c nix shell nixpkgs#duckdb nixpkgs#jq nixpkgs#curl --command bash scripts/eval-import-fixtures.sh
```

The row must carry `instance_id`, `base_commit`, `patch`, and `test_patch`;
identity and SHA-256 digests are checked before use. Do not stage private
material: tracked repository files can enter Nix source paths and therefore
the host store mounted by agents. A live-run preflight refuses a store with
private eval patches left by earlier source imports. It does not purge the
operator's store; use a clean eval substrate when blocked.

`anvil-eval fetch` materializes each fixture's base-commit snapshot: a
single-commit git repo built from the upstream tree at the pinned SHA plus
the environment overlay. Because the snapshot is one fresh commit, no
upstream history — and no gold or hidden material — ever enters an
agent-visible repo. `anvil-eval validate` proves per fixture that the
baseline fails the hidden grader and the gold patch passes it; `--calibrate`
additionally proves the public checks fail at base and pass at gold.

## Commands

```sh
anvil-eval import-private --fixture <dir> --row <pinned-row.json>
anvil-eval fetch                          # materialize pinned snapshots
anvil-eval validate [--task <id>] [--live] [--calibrate]
anvil-eval run   --task <id> --config <file.json> [--auth-json <path>]
anvil-eval compare --config-a a.json --config-b b.json --lever <name> \
                   [--repeats 2] [--ceiling-tokens N]
```

`compare` runs the paired, interleaved two-configuration campaign (task x
repeat x {A,B}, arms adjacent in time), records every per-rollout JSON
(config, code revision, task identity, final grade, Anvil state, turns,
attempts with their resolved model, tokens, duration, gap sequence, failure
category, attention items), and reports public review-ready rate and hidden
pass rate per arm alongside turns, tokens, escalations, and infrastructure
failures. Pairs left unrun by the token ceiling are recorded and the report
flags the comparison incomplete. Small deltas are leads, not proof.

Token guards currently operate at turn boundaries, matching the production
engine. One OpenCode turn can contain many model requests, so both a rollout
allowance and the campaign scheduling ceiling can be overshot by the last
in-flight turn. The Phase A exploratory evidence records this explicitly.

Provider credentials reach the scratch store through the authorized
onboarding path — the same `Store::put_credential` call `anvil auth add`
lands on — sourced from `OPENCODE_AUTH_JSON_FILE` (or `--auth-json`). If
they are unavailable, the live run reports itself blocked rather than
degrading.

## Where the seams are

- `anvild::forge::Forge` — the port the engine consumes for provisioning,
  external state, merge settlement, and push credentials. `GithubClient`
  implements it in production; `anvil_eval::forge::LocalGitForge` is the
  eval-only implementation. There is no backend selector anywhere.
- `anvild::sandbox::nix_bind_args` — the shared host-nix mounts used by both
  the agent sandboxes and the eval verification/grading containers, so no
  agent-influenced code ever executes on the host (N13).
- The deterministic tier (`crates/anvil-eval/tests/local_forge.rs`) drives
  the real engine over a real bare remote with real executed checks, no
  model, no container.
