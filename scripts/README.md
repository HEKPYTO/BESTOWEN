# scripts

Verification tooling. Nothing here is a project dependency and nothing is
shipped in the crate.

| Script | What it does |
|---|---|
| `validate-sarif.sh` | Runs `bestowen-cli check` over a project and validates the emitted log against the published SARIF 2.1.0 schema with `ajv`. |

## Prerequisites

```sh
npm i -g ajv-cli     # or: npx ajv-cli
```

`ajv` is not vendored. The schema is fetched from
`https://json.schemastore.org/sarif-2.1.0.json` on each run, so the script
needs network access. The invariants that matter offline are pinned in
`tests/sarif.rs`, which needs no tooling.

## Why an external validator

Roadmap task 3.8's bar is that the log *validates against the SARIF 2.1.0
schema*, not that it serialises to JSON with the right keys. `tests/sarif.rs`
checks the structural invariants so a regression names itself without any
validator installed; this script is the stronger check, running a real JSON
Schema validator over a real corpus.