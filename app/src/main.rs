#[macro_use]
extern crate rocket;

use rocket::serde::json::Json;
use rocket::State;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use utoipa::{OpenApi, ToSchema};

const DB_PATH: &str = "mistral_vibe.db";

/// Longest accepted user name, in characters.
const MAX_NAME_LEN: usize = 64;
/// Longest accepted skill name, in characters.
const MAX_SKILL_LEN: usize = 32;
/// Largest XP amount a single request may award.
const MAX_XP_PER_REQUEST: i64 = 10_000;
/// Skill credited when a client does not name one.
const DEFAULT_SKILL: &str = "general";

fn db_path() -> String {
    std::env::var("DB_PATH").unwrap_or_else(|_| DB_PATH.to_string())
}

type Db = Mutex<Connection>;

/// Take the connection lock, recovering from poisoning.
///
/// A panic in any handler would otherwise poison the mutex permanently and
/// turn every later request on every endpoint into a 500.
fn lock(db: &Db) -> MutexGuard<'_, Connection> {
    db.lock().unwrap_or_else(|e| e.into_inner())
}

/// Skill names are free-form, so normalize them before they reach the DB:
/// `Rust`, `rust ` and `rust` must all credit the same skill.
fn normalize_skill(raw: Option<&str>) -> Result<String, &'static str> {
    let skill = raw.unwrap_or(DEFAULT_SKILL).trim().to_lowercase();
    if skill.is_empty() {
        return Err("skill must not be empty");
    }
    if skill.chars().count() > MAX_SKILL_LEN {
        return Err("skill is longer than 32 characters");
    }
    Ok(skill)
}

#[derive(Serialize, Deserialize, ToSchema, Clone)]
struct User {
    id: i64,
    name: String,
    /// Total XP across every skill.
    #[schema(example = 175)]
    xp: i64,
    /// XP per skill; absent skills simply have no entry.
    skills: BTreeMap<String, i64>,
}

#[derive(Serialize, Deserialize, ToSchema)]
struct CreateUser {
    name: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
struct XpUpdate {
    #[schema(example = 50)]
    amount: i64,
    /// Skill to credit. Omitted means `general`.
    #[schema(example = "rust")]
    skill: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
struct ErrorResponse {
    #[schema(example = "user not found")]
    error: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
struct LeaderboardRow {
    id: i64,
    name: String,
    /// Total XP, or the XP for the requested skill when `?skill=` is set.
    #[schema(example = 0)]
    xp: i64,
}

type ApiResponse = (rocket::http::Status, Json<serde_json::Value>);

fn error(status: rocket::http::Status, message: &str) -> ApiResponse {
    (status, Json(serde_json::json!({ "error": message })))
}

fn ok<T: Serialize>(status: rocket::http::Status, body: T) -> ApiResponse {
    match serde_json::to_value(body) {
        Ok(v) => (status, Json(v)),
        Err(_) => error(
            rocket::http::Status::InternalServerError,
            "failed to serialize response",
        ),
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn init_db(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS users (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE,
            created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS user_skills (
            user_id INTEGER NOT NULL REFERENCES users(id),
            skill TEXT NOT NULL,
            xp INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (user_id, skill)
        );
        CREATE INDEX IF NOT EXISTS idx_user_skills_skill
            ON user_skills (skill, xp DESC);

        CREATE TABLE IF NOT EXISTS xp_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL REFERENCES users(id),
            amount INTEGER NOT NULL,
            skill TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );",
    )
    .expect("failed to create schema");
}

#[derive(OpenApi)]
#[openapi(
    paths(create_user, get_user, add_xp, get_leaderboard),
    components(schemas(User, CreateUser, XpUpdate, ErrorResponse, LeaderboardRow)),
    tags(
        (name = "users", description = "User XP management"),
    ),
)]
struct ApiDoc;

/// Create a new user
#[utoipa::path(
    post,
    path = "/users",
    request_body = CreateUser,
    responses(
        (status = 201, description = "User created", body = User),
        (status = 400, description = "Invalid name", body = ErrorResponse),
        (status = 409, description = "Name already taken", body = ErrorResponse),
    ),
)]
#[post("/users", format = "json", data = "<user>")]
fn create_user(db: &State<Db>, user: Json<CreateUser>) -> ApiResponse {
    let name = user.name.trim();
    if name.is_empty() {
        return error(rocket::http::Status::BadRequest, "name must not be empty");
    }
    if name.chars().count() > MAX_NAME_LEN {
        return error(
            rocket::http::Status::BadRequest,
            "name is longer than 64 characters",
        );
    }

    let conn = lock(db);
    match conn.execute(
        "INSERT INTO users (name, created_at) VALUES (?1, ?2)",
        rusqlite::params![name, now()],
    ) {
        Ok(_) => {
            let u = User {
                id: conn.last_insert_rowid(),
                name: name.to_string(),
                xp: 0,
                skills: BTreeMap::new(),
            };
            ok(rocket::http::Status::Created, u)
        }
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            error(rocket::http::Status::Conflict, "name already taken")
        }
        Err(_) => error(
            rocket::http::Status::InternalServerError,
            "failed to create user",
        ),
    }
}

/// Get a user's XP by id
#[utoipa::path(
    get,
    path = "/users/{id}",
    params(("id" = i64, Path, description = "User id")),
    responses(
        (status = 200, description = "User found", body = User),
        (status = 404, description = "User not found", body = ErrorResponse),
    ),
)]
#[get("/users/<id>")]
fn get_user(db: &State<Db>, id: i64) -> ApiResponse {
    let conn = lock(db);
    match find_user(&conn, id) {
        Some(u) => ok(rocket::http::Status::Ok, u),
        None => error(rocket::http::Status::NotFound, "user not found"),
    }
}

fn find_user(conn: &Connection, id: i64) -> Option<User> {
    let name = conn
        .query_row(
            "SELECT name FROM users WHERE id = ?1",
            rusqlite::params![id],
            |row| row.get::<_, String>(0),
        )
        .ok()?;
    let skills = load_skills(conn, id);

    Some(User {
        id,
        name,
        xp: total_xp(&skills),
        skills,
    })
}

/// The per-skill rows are the only source of truth for XP, so the total is
/// always derived and cannot drift away from the breakdown.
fn total_xp(skills: &BTreeMap<String, i64>) -> i64 {
    skills.values().fold(0, |sum, xp| sum.saturating_add(*xp))
}

fn load_skills(conn: &Connection, id: i64) -> BTreeMap<String, i64> {
    let Ok(mut stmt) = conn.prepare("SELECT skill, xp FROM user_skills WHERE user_id = ?1") else {
        return BTreeMap::new();
    };
    let Ok(rows) = stmt.query_map(rusqlite::params![id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    }) else {
        return BTreeMap::new();
    };
    rows.filter_map(Result::ok).collect()
}

/// Add XP to a user, credited to one skill
#[utoipa::path(
    post,
    path = "/users/{id}/xp",
    params(("id" = i64, Path, description = "User id")),
    request_body = XpUpdate,
    responses(
        (status = 200, description = "XP updated", body = User),
        (status = 400, description = "Invalid amount or skill", body = ErrorResponse),
        (status = 404, description = "User not found", body = ErrorResponse),
    ),
)]
#[post("/users/<id>/xp", format = "json", data = "<update>")]
fn add_xp(db: &State<Db>, id: i64, update: Json<XpUpdate>) -> ApiResponse {
    let amount = update.amount;
    if amount <= 0 {
        return error(rocket::http::Status::BadRequest, "amount must be positive");
    }
    if amount > MAX_XP_PER_REQUEST {
        return error(
            rocket::http::Status::BadRequest,
            "amount exceeds the per-request limit of 10000",
        );
    }
    let skill = match normalize_skill(update.skill.as_deref()) {
        Ok(skill) => skill,
        Err(message) => return error(rocket::http::Status::BadRequest, message),
    };

    let mut conn = lock(db);
    let tx = match conn.transaction() {
        Ok(tx) => tx,
        Err(_) => {
            return error(
                rocket::http::Status::InternalServerError,
                "failed to start transaction",
            );
        }
    };

    let Some(mut user) = find_user(&tx, id) else {
        return error(rocket::http::Status::NotFound, "user not found");
    };
    // Saturate rather than let SQLite wrap the sum around i64.
    let skill_xp = user
        .skills
        .get(&skill)
        .copied()
        .unwrap_or(0)
        .saturating_add(amount);

    let written = tx
        .execute(
            "INSERT INTO user_skills (user_id, skill, xp) VALUES (?1, ?2, ?3)
             ON CONFLICT (user_id, skill) DO UPDATE SET xp = excluded.xp",
            rusqlite::params![id, skill, skill_xp],
        )
        .and_then(|_| {
            tx.execute(
                "INSERT INTO xp_log (user_id, amount, skill, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![id, amount, skill, now()],
            )
        })
        .and_then(|_| tx.commit());

    if written.is_err() {
        return error(rocket::http::Status::InternalServerError, "failed to add xp");
    }

    user.skills.insert(skill, skill_xp);
    user.xp = total_xp(&user.skills);
    ok(rocket::http::Status::Ok, user)
}

/// Get the XP leaderboard, globally or for one skill
#[utoipa::path(
    get,
    path = "/leaderboard",
    params(
        ("limit" = Option<i64>, Query, description = "Max entries, default 10"),
        ("skill" = Option<String>, Query, description = "Rank by this skill instead of total XP"),
    ),
    responses(
        (status = 200, description = "Leaderboard sorted by XP descending", body = [LeaderboardRow]),
        (status = 400, description = "Invalid skill", body = ErrorResponse),
    ),
)]
#[get("/leaderboard?<limit>&<skill>")]
fn get_leaderboard(db: &State<Db>, limit: Option<i64>, skill: Option<String>) -> ApiResponse {
    let conn = lock(db);
    let limit = limit.unwrap_or(10).clamp(1, 100);

    // `id` breaks ties so equal-XP users keep a stable order between requests.
    // With `?skill=`, only users that have XP in that skill are listed.
    let rows = match skill.as_deref() {
        Some(raw) => {
            let skill = match normalize_skill(Some(raw)) {
                Ok(skill) => skill,
                Err(message) => return error(rocket::http::Status::BadRequest, message),
            };
            query_leaderboard(
                &conn,
                "SELECT u.id, u.name, s.xp
                 FROM user_skills s JOIN users u ON u.id = s.user_id
                 WHERE s.skill = ?1
                 ORDER BY s.xp DESC, u.id ASC LIMIT ?2",
                rusqlite::params![skill, limit],
            )
        }
        None => query_leaderboard(
            &conn,
            "SELECT u.id, u.name, COALESCE(SUM(s.xp), 0) AS xp
             FROM users u LEFT JOIN user_skills s ON s.user_id = u.id
             GROUP BY u.id
             ORDER BY xp DESC, u.id ASC LIMIT ?1",
            rusqlite::params![limit],
        ),
    };

    match rows {
        Some(rows) => ok(rocket::http::Status::Ok, rows),
        None => error(
            rocket::http::Status::InternalServerError,
            "failed to read leaderboard",
        ),
    }
}

fn query_leaderboard(
    conn: &Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Option<Vec<LeaderboardRow>> {
    let mut stmt = conn.prepare(sql).ok()?;
    let rows = stmt
        .query_map(params, |row| {
            Ok(LeaderboardRow {
                id: row.get(0)?,
                name: row.get(1)?,
                xp: row.get(2)?,
            })
        })
        .ok()?;
    Some(rows.filter_map(Result::ok).collect())
}

fn build_rocket(conn: Connection) -> rocket::Rocket<rocket::Build> {
    init_db(&conn);

    rocket::build()
        .mount("/", routes![create_user, get_user, add_xp, get_leaderboard])
        .mount(
            "/",
            utoipa_swagger_ui::SwaggerUi::new("/swagger-ui/<_..>")
                .url("/api-docs/openapi.json", ApiDoc::openapi()),
        )
        .manage(Mutex::new(conn))
}

#[launch]
fn rocket() -> _ {
    let conn = Connection::open(db_path()).expect("failed to open database");
    build_rocket(conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rocket::http::{ContentType, Status};
    use rocket::local::blocking::Client;

    fn client() -> Client {
        let conn = Connection::open_in_memory().expect("in-memory db");
        Client::tracked(build_rocket(conn)).expect("valid rocket")
    }

    fn create(client: &Client, name: &str) -> (Status, serde_json::Value) {
        let res = client
            .post("/users")
            .header(ContentType::JSON)
            .body(format!(r#"{{"name":"{name}"}}"#))
            .dispatch();
        let status = res.status();
        (status, res.into_json().expect("json body"))
    }

    fn post_xp(client: &Client, id: i64, body: &str) -> (Status, serde_json::Value) {
        let res = client
            .post(format!("/users/{id}/xp"))
            .header(ContentType::JSON)
            .body(body)
            .dispatch();
        let status = res.status();
        (status, res.into_json().expect("json body"))
    }

    fn add_xp(client: &Client, id: i64, amount: i64) -> (Status, serde_json::Value) {
        post_xp(client, id, &format!(r#"{{"amount":{amount}}}"#))
    }

    fn add_skill_xp(
        client: &Client,
        id: i64,
        skill: &str,
        amount: i64,
    ) -> (Status, serde_json::Value) {
        post_xp(
            client,
            id,
            &format!(r#"{{"amount":{amount},"skill":"{skill}"}}"#),
        )
    }

    fn leaderboard(client: &Client, query: &str) -> Vec<LeaderboardRow> {
        client
            .get(format!("/leaderboard{query}"))
            .dispatch()
            .into_json()
            .expect("json body")
    }

    #[test]
    fn create_and_fetch_user() {
        let client = client();
        let (status, body) = create(&client, "casimir");
        assert_eq!(status, Status::Created);
        assert_eq!(body["name"], "casimir");
        assert_eq!(body["xp"], 0);
        assert_eq!(body["skills"], serde_json::json!({}));

        let id = body["id"].as_i64().unwrap();
        let res = client.get(format!("/users/{id}")).dispatch();
        assert_eq!(res.status(), Status::Ok);
        assert_eq!(
            res.into_json::<serde_json::Value>().unwrap()["name"],
            "casimir"
        );
    }

    #[test]
    fn duplicate_name_conflicts() {
        let client = client();
        create(&client, "casimir");
        let (status, _) = create(&client, "casimir");
        assert_eq!(status, Status::Conflict);
    }

    #[test]
    fn blank_and_overlong_names_rejected() {
        let client = client();
        assert_eq!(create(&client, "   ").0, Status::BadRequest);
        assert_eq!(create(&client, &"a".repeat(65)).0, Status::BadRequest);
        assert_eq!(create(&client, &"a".repeat(64)).0, Status::Created);
    }

    #[test]
    fn missing_user_is_404() {
        let client = client();
        assert_eq!(
            client.get("/users/999").dispatch().status(),
            Status::NotFound
        );
        assert_eq!(add_xp(&client, 999, 50).0, Status::NotFound);
    }

    #[test]
    fn xp_without_a_skill_lands_in_general() {
        let client = client();
        let id = create(&client, "casimir").1["id"].as_i64().unwrap();

        assert_eq!(add_xp(&client, id, 50).1["xp"], 50);
        let (status, body) = add_xp(&client, id, 25);
        assert_eq!(status, Status::Ok);
        assert_eq!(body["xp"], 75);
        assert_eq!(body["skills"], serde_json::json!({ "general": 75 }));

        let res = client.get(format!("/users/{id}")).dispatch();
        assert_eq!(res.into_json::<serde_json::Value>().unwrap()["xp"], 75);
    }

    #[test]
    fn xp_accumulates_per_skill_and_totals_up() {
        let client = client();
        let id = create(&client, "casimir").1["id"].as_i64().unwrap();

        add_skill_xp(&client, id, "rust", 100);
        add_skill_xp(&client, id, "design", 25);
        let (status, body) = add_skill_xp(&client, id, "rust", 50);
        assert_eq!(status, Status::Ok);
        assert_eq!(body["xp"], 175);
        assert_eq!(
            body["skills"],
            serde_json::json!({ "rust": 150, "design": 25 })
        );

        // The same breakdown must come back from a fresh read.
        let body: serde_json::Value = client
            .get(format!("/users/{id}"))
            .dispatch()
            .into_json()
            .unwrap();
        assert_eq!(body["xp"], 175);
        assert_eq!(body["skills"]["rust"], 150);
        assert_eq!(body["skills"]["design"], 25);
    }

    #[test]
    fn skill_names_are_normalized() {
        let client = client();
        let id = create(&client, "casimir").1["id"].as_i64().unwrap();

        add_skill_xp(&client, id, "Rust", 10);
        add_skill_xp(&client, id, "  RUST  ", 5);
        let body = add_skill_xp(&client, id, "rust", 5).1;
        assert_eq!(body["skills"], serde_json::json!({ "rust": 20 }));
    }

    #[test]
    fn invalid_skills_rejected() {
        let client = client();
        let id = create(&client, "casimir").1["id"].as_i64().unwrap();

        assert_eq!(add_skill_xp(&client, id, "   ", 10).0, Status::BadRequest);
        assert_eq!(
            add_skill_xp(&client, id, &"s".repeat(MAX_SKILL_LEN + 1), 10).0,
            Status::BadRequest
        );
        assert_eq!(
            add_skill_xp(&client, id, &"s".repeat(MAX_SKILL_LEN), 10).0,
            Status::Ok
        );
    }

    #[test]
    fn invalid_xp_amounts_rejected() {
        let client = client();
        let id = create(&client, "casimir").1["id"].as_i64().unwrap();

        assert_eq!(add_xp(&client, id, 0).0, Status::BadRequest);
        assert_eq!(add_xp(&client, id, -100).0, Status::BadRequest);
        assert_eq!(
            add_xp(&client, id, MAX_XP_PER_REQUEST + 1).0,
            Status::BadRequest
        );

        // A rejected request must not have moved the total or any skill.
        let body: serde_json::Value = client
            .get(format!("/users/{id}"))
            .dispatch()
            .into_json()
            .unwrap();
        assert_eq!(body["xp"], 0);
        assert_eq!(body["skills"], serde_json::json!({}));
    }

    #[test]
    fn leaderboard_sorts_by_xp_then_id() {
        let client = client();
        let a = create(&client, "a").1["id"].as_i64().unwrap();
        let b = create(&client, "b").1["id"].as_i64().unwrap();
        let c = create(&client, "c").1["id"].as_i64().unwrap();

        add_xp(&client, a, 100);
        add_xp(&client, b, 300);
        add_xp(&client, c, 100);

        let rows = leaderboard(&client, "");
        let order: Vec<i64> = rows.iter().map(|r| r.id).collect();
        // b leads; a and c are tied on XP, so the lower id wins the tiebreak.
        assert_eq!(order, vec![b, a, c]);
    }

    #[test]
    fn skill_leaderboard_ranks_by_that_skill_only() {
        let client = client();
        let a = create(&client, "a").1["id"].as_i64().unwrap();
        let b = create(&client, "b").1["id"].as_i64().unwrap();
        let c = create(&client, "c").1["id"].as_i64().unwrap();

        add_skill_xp(&client, a, "rust", 100);
        add_skill_xp(&client, b, "rust", 50);
        add_skill_xp(&client, b, "design", 500);
        add_skill_xp(&client, c, "design", 10);

        // b leads on totals (550) but trails a on rust alone.
        assert_eq!(
            leaderboard(&client, "")
                .iter()
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            vec![b, a, c]
        );

        let rust = leaderboard(&client, "?skill=Rust");
        assert_eq!(
            rust.iter().map(|r| (r.id, r.xp)).collect::<Vec<_>>(),
            vec![(a, 100), (b, 50)]
        );

        // c has no rust XP at all, so it is absent rather than listed at zero.
        assert!(!rust.iter().any(|r| r.id == c));

        assert!(leaderboard(&client, "?skill=welding").is_empty());
    }

    #[test]
    fn skill_leaderboard_respects_limit() {
        let client = client();
        for n in 0..3 {
            let id = create(&client, &format!("user{n}")).1["id"].as_i64().unwrap();
            add_skill_xp(&client, id, "rust", 10 + n);
        }
        assert_eq!(leaderboard(&client, "?skill=rust&limit=2").len(), 2);
    }

    #[test]
    fn invalid_leaderboard_skill_rejected() {
        let client = client();
        let res = client.get("/leaderboard?skill=%20%20").dispatch();
        assert_eq!(res.status(), Status::BadRequest);
    }

    #[test]
    fn leaderboard_limit_is_clamped() {
        let client = client();
        for n in 0..3 {
            create(&client, &format!("user{n}"));
        }

        assert_eq!(leaderboard(&client, "?limit=2").len(), 2);
        // Out-of-range limits clamp instead of erroring.
        assert_eq!(leaderboard(&client, "?limit=-5").len(), 1);
    }

    #[test]
    fn lock_survives_a_poisoned_mutex() {
        let db: Db = Mutex::new(Connection::open_in_memory().unwrap());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = db.lock().unwrap();
            panic!("poison the mutex");
        }));
        assert!(db.is_poisoned());
        // Must still hand back a usable connection.
        let conn = lock(&db);
        conn.execute_batch("SELECT 1")
            .expect("connection still usable");
    }
}
