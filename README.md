# LoreVault

A self-hostable storage and authentication service for [Lore](https://github.com/EpicGames/lore) repositories. LoreVault adds user accounts, repository management, and access control on top of the Lore VCS protocol.

> **Status:** Early development. Core scaffold is in place; gRPC gateway and full auth middleware are in progress.

---

## Getting Started

The easiest way to try LoreVault is to pull the published container and run it locally:

```bash
docker pull ghcr.io/dristic/lorevault:latest
docker run -p 3000:3000 -p 9001:9001 -v lorevault-data:/app/data \
  -e LV__SERVER__PUBLIC_URL=http://localhost:9001 \
  ghcr.io/dristic/lorevault:latest
```

The REST API will be available at `http://localhost:3000` and the gRPC gateway at `localhost:9001`. The `-v` flag keeps the SQLite database and the key that signs logins, which is created on first run, in a named volume across container restarts.

This runs the gateway without TLS, which Lore clients only accept for `localhost`. To use LoreVault from other machines, set `LV__SERVER__PUBLIC_URL` to an `https://` address, and either mount a certificate and point `LV__SERVER__TLS_CERT` and `LV__SERVER__TLS_KEY` at it, or put a proxy that handles TLS in front.

A bootstrap admin user is created on first run (`admin` / `lorevault` by default — override via `config/local.toml` or `LV__ADMIN__*` env vars). Its password has to be changed before the account can do anything else: run `lorevault login http://localhost:3000 --user admin`, then `lorevault passwd`, or log in with the Lore CLI and follow the login page.

Wrong passwords are limited to 10 per account from one address every 15 minutes. If the REST API is behind a reverse proxy, set `LV__SERVER__TRUSTED_PROXIES` to the proxy's address so that this works per visitor.

---

## Local Development

**Prerequisites:** `cargo`, `sqlx-cli`

```bash
# 1. Run database migrations (creates ./data/lorevault.db if it doesn't exist)
sqlx migrate run --database-url sqlite:./data/lorevault.db

# 2. Start the server
cargo run -p lv-api
```

No external services are required — LoreVault runs against a single SQLite file. The REST API is available at `http://localhost:3000` and the gRPC gateway at `localhost:9001`.

Configuration is loaded from `config/default.toml`. Override locally by creating `config/local.toml` (git-ignored) or via environment variables prefixed with `LV__` (e.g. `LV__AUTH__JWT_SECRET=...`).

---

## Contributing

If you are interested in contributing to LoreVault read through the [CONTRIBUTING.md](CONTRIBUTING.md).

---

## License

LoreVault is dual licensed under the AGPL 3.0 or a Commercial license. For more information visit [lorevault.io](https://lorevault.io)
