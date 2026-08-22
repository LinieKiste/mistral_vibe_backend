#[macro_use]
extern crate rocket;

use rocket::serde::json::Json;
use rocket::{Request, State};
use rocket::request::{FromRequest, Outcome};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use utoipa::{
    openapi::security::{ApiKey, ApiKeyValue, SecurityScheme},
    Modify, OpenApi, ToSchema,
};

const DB_PATH: &str = "/data/mistral_vibe.db";

struct ApiKeyGuard;

#[rocket::async_trait]
impl<'r> FromRequest<'r> for ApiKeyGuard {
    type Error = String;

    async fn from_request(request: &'r Request<'_>) -> Outcome<Self, Self::Error> {
        let expected = std::env::var("API_KEY").unwrap_or_default();
        match request.headers().get_one("X-API-Key") {
            Some(key) if !expected.is_empty() && key == expected => Outcome::Success(ApiKeyGuard),
            _ => Outcome::Error((rocket::http::Status::Unauthorized, "invalid or missing X-API-Key".to_string())),
        }
    }
}

fn db_path() -> String {
    std::env::var("DB_PATH").unwrap_or_else(|_| DB_PATH.to_string())
}

type Db = Mutex<Connection>;

#[derive(Serialize, Deserialize, ToSchema, Clone)]
struct User {
    id: i64,
    name: String,
    #[schema(example = 0)]
    xp: i64,
}

#[derive(Serialize, Deserialize, ToSchema)]
struct CreateUser {
    name: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
struct XpUpdate {
    #[schema(example = 50)]
    amount: i64,
}

#[derive(Serialize, Deserialize, ToSchema)]
struct ErrorResponse {
    #[schema(example = "user not found")]
    error: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
struct LeaderboardRow {
    name: String,
    #[schema(example = 0)]
    xp: i64,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn init_db(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS users (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE,
            xp INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL
        );",
    )
    .expect("failed to create users table");

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS xp_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL REFERENCES users(id),
            amount INTEGER NOT NULL,
            category TEXT NOT NULL DEFAULT 'general',
            created_at INTEGER NOT NULL
        );",
    )
    .expect("failed to create xp_log table");
}

#[derive(OpenApi)]
#[openapi(
    paths(create_user, get_user, add_user, get_leaderboard),
    components(schemas(User, CreateUser, XpUpdate, ErrorResponse, LeaderboardRow)),
    tags(
        (name = "users", description = "User XP management"),
    ),
    modifiers(&AuthModifier)
)]
struct ApiDoc;

struct AuthModifier;

impl Modify for AuthModifier {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let scheme = SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("X-API-Key")));
        let mut components = openapi.components.take().unwrap_or_default();
        components.add_security_scheme("ApiKeyAuth", scheme);
        openapi.components = Some(components);
    }
}

/// Create a new user
#[utoipa::path(
    post,
    path = "/users",
    request_body = CreateUser,
    responses(
        (status = 201, description = "User created", body = User),
        (status = 409, description = "Name already taken", body = ErrorResponse),
    ),
    security(("ApiKeyAuth" = []))
)]
#[post("/users", format = "json", data = "<user>")]
fn create_user(db: &State<Db>, user: Json<CreateUser>, _key: ApiKeyGuard) -> (rocket::http::Status, Json<serde_json::Value>) {
    let conn = db.lock().unwrap();
    match conn.execute(
        "INSERT INTO users (name, xp, created_at) VALUES (?1, 0, ?2)",
        rusqlite::params![user.name.trim(), now()],
    ) {
        Ok(_) => {
            let id = conn.last_insert_rowid();
            let u = User { id, name: user.name.trim().to_string(), xp: 0 };
            (rocket::http::Status::Created, Json(serde_json::to_value(u).unwrap()))
        }
        Err(_) => (
            rocket::http::Status::Conflict,
            Json(serde_json::json!({"error": "name already taken"})),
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
    security(("ApiKeyAuth" = []))
)]
#[get("/users/<id>")]
fn get_user(db: &State<Db>, id: i64, _key: ApiKeyGuard) -> (rocket::http::Status, Json<serde_json::Value>) {
    let conn = db.lock().unwrap();
    match conn.query_row(
        "SELECT id, name, xp FROM users WHERE id = ?1",
        rusqlite::params![id],
        |row| {
            Ok(User {
                id: row.get(0)?,
                name: row.get(1)?,
                xp: row.get(2)?,
            })
        },
    ) {
        Ok(u) => (rocket::http::Status::Ok, Json(serde_json::to_value(u).unwrap())),
        Err(_) => (rocket::http::Status::NotFound, Json(serde_json::json!({"error": "user not found"}))),
    }
}

fn get_user_typed(conn: &Connection, id: i64) -> Option<User> {
    conn.query_row(
        "SELECT id, name, xp FROM users WHERE id = ?1",
        rusqlite::params![id],
        |row| {
            Ok(User {
                id: row.get(0)?,
                name: row.get(1)?,
                xp: row.get(2)?,
            })
        },
    )
    .ok()
}

/// Add XP to a user
#[utoipa::path(
    post,
    path = "/users/{id}/xp",
    params(("id" = i64, Path, description = "User id")),
    request_body = XpUpdate,
    responses(
        (status = 200, description = "XP updated", body = User),
        (status = 404, description = "User not found", body = ErrorResponse),
    ),
    security(("ApiKeyAuth" = []))
)]
#[post("/users/<id>/xp", format = "json", data = "<update>")]
fn add_user(
    db: &State<Db>,
    id: i64,
    update: Json<XpUpdate>,
    _key: ApiKeyGuard,
) -> (rocket::http::Status, Json<serde_json::Value>) {
    let conn = db.lock().unwrap();
    let n = conn
        .execute(
            "UPDATE users SET xp = xp + ?1 WHERE id = ?2",
            rusqlite::params![update.amount, id],
        )
        .unwrap_or(0);
    if n == 0 {
        return (
            rocket::http::Status::NotFound,
            Json(serde_json::json!({"error": "user not found"})),
        );
    }
    let _ = conn.execute(
        "INSERT INTO xp_log (user_id, amount, category, created_at) VALUES (?1, ?2, 'general', ?3)",
        rusqlite::params![id, update.amount, now()],
    );
    let u = get_user_typed(&conn, id).unwrap();
    (rocket::http::Status::Ok, Json(serde_json::to_value(u).unwrap()))
}

/// Get the global XP leaderboard
#[utoipa::path(
    get,
    path = "/leaderboard",
    params(("limit" = i64, Query, description = "Max entries, default 10")),
    responses(
        (status = 200, description = "Leaderboard sorted by XP descending", body = [LeaderboardRow]),
    ),
    security(("ApiKeyAuth" = []))
)]
#[get("/leaderboard?<limit>")]
fn get_leaderboard(db: &State<Db>, limit: Option<i64>, _key: ApiKeyGuard) -> Json<Vec<LeaderboardRow>> {
    let conn = db.lock().unwrap();
    let limit = limit.unwrap_or(10).clamp(1, 100);
    let mut stmt = conn
        .prepare("SELECT name, xp FROM users ORDER BY xp DESC LIMIT ?1")
        .unwrap();
    let rows = stmt
        .query_map(rusqlite::params![limit], |row| {
            Ok(LeaderboardRow {
                name: row.get(0)?,
                xp: row.get(1)?,
            })
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    Json(rows)
}

#[launch]
fn rocket() -> _ {
    let conn = Connection::open(db_path()).expect("failed to open database");
    init_db(&conn);

    let openapi = ApiDoc::openapi();
    rocket::build()
        .mount("/", routes![create_user, get_user, add_user, get_leaderboard])
        .mount(
            "/",
            utoipa_swagger_ui::SwaggerUi::new("/swagger-ui").url("/api-docs/openapi.json", openapi),
        )
        .manage(Mutex::new(conn))
}
