# Contributing to LoreVault

## Contributor License Agreement

**You must sign the CLA before your pull request can be merged.**

LoreVault is dual-licensed under AGPL-3.0 (open source) and a commercial license (for hosted
deployments). To preserve the ability to offer both licenses, we need contributors to grant
LoreVault the right to distribute their contributions under either license.

By signing, you:
- Retain full copyright over your contribution
- Grant LoreVault a perpetual, irrevocable license to distribute your contribution under AGPL-3.0
- Grant LoreVault a perpetual, irrevocable license to distribute your contribution under
  commercial terms

**Sign the CLA**: [CLA link TBD — will be added before the first external PR is accepted]

If you are contributing on behalf of an employer, a corporate CLA is required. Contact
hello@lorevault.dev.

## Development Setup

```bash
# Prerequisites: cargo, protoc, sqlx-cli
sqlx migrate run --database-url sqlite:./data/lorevault.db
cargo run -p lv-api
```

No external services (Postgres, Redis, MinIO) are required — LoreVault runs against a single
SQLite file. See `config/default.toml` for all configuration keys. Copy to `config/local.toml`
and override as needed.

## Code Style

- `cargo clippy -- -D warnings` must pass (enforced in CI)
- `cargo fmt` before every commit
- No `unwrap()` or `expect()` in library code — propagate errors with `?`
- `tracing::instrument` on every public async function in service layers
- SQL is not checked at compile time — cover new or changed queries with tests in
  `lv-storage-sqlite/tests/storage.rs`

## Pull Request Guidelines

- One logical change per PR
- Include a migration if your change touches the database schema
- Tests for new query paths; integration tests preferred over unit mocks for DB code
- Reference any related issue in the PR description
