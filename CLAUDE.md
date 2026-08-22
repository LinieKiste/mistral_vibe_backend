# Mistral Vibe Backend

XP-tracking API for the SF Mistral Hackathon pet idea: clients (vibe coding
integrations) report coding progress, the backend accumulates XP per user.

Idea/spec note: `~/zettelkasten/zettelkasten/SF Mistral Hackathon.md`

## Current status: deployed at https://mistral-vibe.wallwitz.tech

Clients point at that domain; anyone with internet reaches it, not just the
room. Running on the laptop still works and is the faster loop while
developing. No API key auth either way.

## Workflow

1. Implement the change
2. Test it (`cd app && cargo test`, plus manual checks as needed)
3. Deploy (see below) if the change should be live
4. Update documentation in Obsidian (`~/zettelkasten/zettelkasten/SF Mistral Hackathon.md`)

### Local run

```sh
cd app && cargo run --release
```

- API: `http://<laptop-ip>:8000` (default Rocket binds 127.0.0.1 — use
  `ROCKET_ADDRESS=0.0.0.0` when others should reach it, e.g. for the hackathon
  demo)
- Swagger UI: `http://<laptop-ip>:8000/swagger-ui/`
- OpenAPI spec: `http://<laptop-ip>:8000/api-docs/openapi.json`
- SQLite DB: `app/mistral_vibe.db` — gitignored, and the default path is
  *relative*, so it lands in whatever directory you launch from. Run from `app/`
  or set `DB_PATH` explicitly.

Port 8000 is Rocket's default for a bare `cargo run`. The `8002` in
`.env.example` applies only to the Docker/Traefik setup below.

### Endpoints

| Method | Path | Body | Description |
|---|---|---|---|
| POST | `/users` | `{"name": "..."}` | create user (400 blank/>64 chars, 409 duplicate) |
| GET | `/users/<id>` | — | fetch user: total `xp` plus a `skills` breakdown |
| POST | `/users/<id>/xp` | `{"amount": 50, "skill": "rust"}` | add XP to one skill (400 unless `0 < amount <= 10000`; `skill` optional, defaults to `general`, max 32 chars) |
| GET | `/leaderboard?limit=10&skill=rust` | — | users sorted by XP desc, id asc; limit clamped to 1..100. Without `skill` it ranks total XP; with it, only that skill's XP, and only users who have some |

Skill names are free-form — clients invent them and the first XP report creates
the row. They are trimmed and lowercased, so `Rust`, `  RUST ` and `rust` are
the same skill.

`GET /users/<id>` keeps `xp` as the sum across all skills, so pre-skills clients
that only read `xp` keep working:

```json
{ "id": 1, "name": "casimir", "xp": 175, "skills": { "rust": 150, "design": 25 } }
```

An XP update writes the `user_skills` row and the `xp_log` row in one
transaction, so the totals and the audit trail cannot diverge.

### Tests

```sh
cd app && cargo test
```

Integration tests drive all four endpoints through Rocket's blocking test
client against an in-memory SQLite DB — no fixture files, nothing to clean up.

### Schema

- `users`: id, name (unique), created_at
- `user_skills`: user_id, skill, xp — primary key `(user_id, skill)`, indexed on
  `(skill, xp DESC)` for the per-skill leaderboard.
- `xp_log`: id, user_id, amount, skill, created_at — one row per XP report.

`user_skills` is the only source of truth for XP. A user's total is summed on
read rather than cached on `users`, so there is no denormalized field to keep in
sync. There is no migration code: the DB is created from scratch by `init_db`,
and there is no data worth preserving yet — delete `app/mistral_vibe.db` if the
schema changes.

## Deployment

Live on hostinger, same pattern as `adressen`/`dashboard`: Dockerfile
(multi-stage rust:latest → debian slim), docker-compose with Traefik labels,
`COMPOSE_PROJECT_NAME=mistral-vibe`, `DOMAIN=mistral-vibe.wallwitz.tech`,
`PORT=8002`. `.env` gitignored; `.env.example` committed.

The checkout lives at `/docker/mistral-vibe/app` on the box:

```sh
ssh hostinger
cd /docker/mistral-vibe/app && git pull && docker compose up -d --build
```

Traefik runs host-networked, which is why the label is
`loadbalancer.server.url=http://127.0.0.1:${PORT}` rather than the usual
`loadbalancer.server.port` — the container publishes on `127.0.0.1:8002` and
Traefik reaches it there.

Two traps, both already hit:

- `DB_PATH` must be `/data/mistral_vibe.db` (it is in `.env.example`) or the
  binary writes its relative default into the container filesystem and the
  `./data` volume stays empty.
- **Create the DNS record before first boot.** Traefik asks Let's Encrypt for a
  certificate as soon as the router appears; if the A record is not there yet
  the challenge fails with NXDOMAIN and Traefik serves its self-signed default
  cert forever after. It does not retry on `docker restart` or on
  `docker compose up --force-recreate` — only restarting Traefik itself
  (`docker restart traefik-traefik-1`, a few seconds of downtime for every site
  on the box) makes it order the cert again. Symptom: the API answers 200 on
  `127.0.0.1:8002` and through Traefik, but every client rejects the TLS cert.

Wipe the live DB (there is no migration path) with:

```sh
cd /docker/mistral-vibe/app && docker compose down && rm data/mistral_vibe.db && docker compose up -d
```
