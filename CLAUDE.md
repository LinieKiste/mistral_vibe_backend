# Mistral Vibe Backend

XP-tracking API for the SF Mistral Hackathon pet idea: clients (vibe coding
integrations) report coding progress, the backend accumulates XP per user.

## Current status: running locally on the laptop

The server runs on the laptop and clients connect via the local network. No
deployment to hostinger, no API key auth.

```sh
cd app && cargo run --release
```

- API: `http://<laptop-ip>:8000` (default Rocket binds 127.0.0.1 — use
  `ROCKET_ADDRESS=0.0.0.0` when others should reach it, e.g. for the hackathon
  demo)
- Swagger UI: `http://<laptop-ip>:8000/swagger-ui/`
- OpenAPI spec: `http://<laptop-ip>:8000/api-docs/openapi.json`
- SQLite DB: `app/mistral_vibe.db` (overridable with `DB_PATH`)

### Endpoints

| Method | Path | Body | Description |
|---|---|---|---|
| POST | `/users` | `{"name": "..."}` | create user (409 on duplicate) |
| GET | `/users/<id>` | — | fetch user + XP |
| POST | `/users/<id>/xp` | `{"amount": 50}` | add XP (logged to `xp_log`) |
| GET | `/leaderboard?limit=10` | — | users sorted by XP desc |

### Schema

- `users`: id, name (unique), xp, created_at
- `xp_log`: id, user_id, amount, category, created_at — `category` exists in the
  DB but the API does not expose it yet; clients currently send flat `amount`.

## Deployment (unused, kept for completeness)

Hostinger stack identical to `adressen`/`dashboard` pattern: Dockerfile
(multi-stage rust:latest → debian slim), docker-compose with Traefik labels,
`COMPOSE_PROJECT_NAME=mistral-vibe`, `DOMAIN=*.wallwitz.tech`, `PORT=8002`.
`.env` gitignored; `.env.example` committed. Not deployed — hackathon is LAN-only.
