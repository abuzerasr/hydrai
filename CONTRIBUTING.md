# Contributing

Thank you for helping Hydrai grow a new head.

## Setup

Only Docker is needed. The script runs cargo in the official Rust image:

```bash
scripts/cargo.sh test                              # all tests
scripts/cargo.sh clippy --all-targets -- -D warnings
scripts/cargo.sh fmt
```

## Rules

- Every change comes with a test. End-to-end tests in `tests/gateway.rs` run real HTTP
  against fake providers; add a case there for anything a caller can see.
- `clippy -D warnings` and `cargo fmt` must pass.
- Never log prompts, answers, or any secret.
- Keep the core small: new providers and connectors are plugins, not special cases.

## Sign-off (DCO)

We use the [Developer Certificate of Origin](https://developercertificate.org/) instead
of a CLA. Sign each commit:

```bash
git commit -s -m "Add X"
```

This adds `Signed-off-by: Your Name <you@example.com>`, which says you wrote the change
or have the right to submit it under the project's license.
