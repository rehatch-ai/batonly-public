# What Batonly works with

Batonly's automatic tests cover two AI agent runtimes on the sharer's computer: OpenClaw and Hermes Agent. This page lists the versions our automatic tests run against, the system each test ran on, when it ran, and who confirmed it.

**The table shows automatic tests of the connection between Batonly and each agent program. It does not show that you can share that program from the Batonly app.** Today you can share OpenClaw 2026.11.3. Hermes Agent cannot be shared from the Batonly app yet. On Linux, one reviewed version can be turned on from the terminal; this is experimental. That version is commit b5f15a6d3188e94f815d504d5ebbeb926e1bd08a.

<!-- works-with:start -->
| Runtime | Version | System | Tested | Confirmed by |
| --- | --- | --- | --- | --- |
| Hermes Agent | b5f15a6d3188e94f815d504d5ebbeb926e1bd08a (Python 3.14) | Linux x86_64 | 2026-12-24 | batonly-bot (run 1955) |
| Hermes Agent | b5f15a6d3188e94f815d504d5ebbeb926e1bd08a (Python 3.14) | Windows x86_64 | 2026-12-24 | batonly-bot (run 1955) |
| OpenClaw | 2026.11.3 (Node 24.22.3) | Linux x86_64 | 2026-12-24 | batonly-bot (run 1955) |
<!-- works-with:end -->

**The Hermes Agent rows from 24 December 2026 (Linux and Windows) are automatic connection tests only.** They are not a sharing test and do not show a task has run on a real machine: the released app does not share Hermes Agent on macOS or Windows. On Linux, one reviewed version can be turned on from the terminal; this is experimental.

## How this table is kept true

The table is generated from these sources and cannot drift from them:

- `scripts/contract/versions.env`: the pinned versions (`OPENCLAW_PINNED`, `NODE_VERSION`, `HERMES_PINNED`, `HERMES_PYTHON`). These are the versions Batonly supports ([docs/dev/scope.md](dev/scope.md), rule 1).
- `.github/workflows/runtime-contract.yml`: the pinned legs of the runtime contract tests, and the system each leg runs on.
- `docs/works-with-runs.json`: the latest successful runtime-contract run for each pinned leg: the date, who confirmed it, the run number and the job. It is taken from GitHub's workflow runs and their jobs, and refreshed with `python3 -I scripts/docs/works_with.py --refresh` (needs the `gh` command signed in).
- `docs/works-with-outside.json`: confirmed tests by people outside the project (see below).

`python3 -I scripts/docs/works_with.py --write` regenerates the table between the markers. `--check` fails when the table in this file differs from those sources, when a leg of the workflow has no run in `docs/works-with-runs.json`, or when a run's version is not the pin in `versions.env`. The `--check` step runs in CI, so a pin bump or a new leg that forgets this table fails the build. Rows are kept sorted by runtime, system, version and who confirmed them.

## Other runtime versions: "not supported yet"

If someone reports a problem with an OpenClaw or Hermes version that is not in the table above, it is **not supported yet**, and it is not a Batonly bug. Nobody chases it ([docs/dev/scope.md](dev/scope.md), rules 1 and 2). The helper bot adds the label `not supported yet` and posts sentence D4 of [docs/bot-words.md](bot-words.md). A person who answers by hand adds the same label and may post this longer answer instead:

> Thanks for the report. That runtime version is not in the supported table on this page, so it is not supported yet. It is not a Batonly bug and we do not chase it. We support a version only after its contract tests pass and its settings are reviewed ([docs/dev/scope.md](dev/scope.md), rule 1). Running the contract tests against it and posting the result helps (see [CONTRIBUTING.md](../CONTRIBUTING.md)).

The longer answer also says how to help with the contract tests, which D4 does not. Every sentence the helper bot posts is in [docs/bot-words.md](bot-words.md).

The label is made in the repository with this name, colour and description:

```sh
gh api -X POST repos/<owner>/<repo>/labels \
  -f name='not supported yet' -f color=d4c5f9 \
  -f description='A runtime version outside the tested table. Not a bug; not supported yet; we do not chase it.'
```

It is reversible with `gh api -X DELETE 'repos/<owner>/<repo>/labels/not%20supported%20yet'`.

## Confirmed tests by outside people

A confirmed test by a person outside the project adds a row with their name and a link to their report. To add one, edit `docs/works-with-outside.json` and add an object to `"tests"`:

```json
{
  "name": "Alex",
  "runtime": "hermes",
  "version": "b5f15a6d3188e94f815d504d5ebbeb926e1bd08a",
  "system": "macOS arm64",
  "date": "2026-12-24",
  "link": "https://github.com/<owner>/<repo>/issues/123"
}
```

`runtime` is `openclaw` or `hermes`. `version` is the runtime version tested, `system` is the computer and operating system, `date` is `YYYY-MM-DD`, and `link` is the public issue, pull request or discussion with the contract test result. Then run:

```sh
python3 -I scripts/docs/works_with.py --write
python3 -I scripts/docs/works_with.py --check
```

The rows are sorted with the others and checked by `--check` in CI.
