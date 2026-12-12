use argon2::{
    password_hash::{
        Error as PasswordError, PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
    },
    Argon2,
};
use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    routing::{get, post},
    Json, Router,
};
use rand_core::{OsRng, RngCore};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use tower_http::services::ServeDir;

const SESSION_COOKIE: &str = "vector_valley_session_sprint03_student";
const SESSION_TTL: Duration = Duration::from_secs(8 * 60 * 60);

type ApiError = (StatusCode, Json<ErrorResponse>);

struct AppState {
    db: Mutex<Connection>,
    sessions: Mutex<HashMap<String, Session>>,
    auth_slots: Semaphore,
}

struct Session {
    user_id: i64,
    expires_at: Instant,
}

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

#[derive(Serialize)]
struct ErrorResponse {
    error: &'static str,
}

#[derive(Serialize)]
struct StateResponse {
    state: Progress,
}

#[derive(Serialize)]
struct Progress {
    weather: i64,
    catches: Vec<i64>,
}

#[derive(Deserialize)]
struct ProgressRequest {
    weather: i64,
    catches: Vec<i64>,
    turn: Option<Turn>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct Turn {
    battle_id: String,
    turn_no: i64,
    encounter: i64,
    action: String,
    enemy_action: String,
    player_hp: i64,
    enemy_hp: i64,
    outcome: String,
}

impl ProgressRequest {
    fn validate(&self) -> Result<(), ApiError> {
        if !(0..=2).contains(&self.weather) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "Cuaca harus bernilai 0 sampai 2.",
            ));
        }
        let mut seen = [false; 3];
        for &id in &self.catches {
            if !(1..=3).contains(&id) || seen[(id - 1) as usize] {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    "ID tangkapan harus unik dan bernilai 1 sampai 3.",
                ));
            }
            seen[(id - 1) as usize] = true;
        }
        if let Some(turn) = &self.turn {
            if turn.turn_no <= 0
                || !(0..=3).contains(&turn.encounter)
                || turn.player_hp < 0
                || turn.enemy_hp < 0
                || [
                    &turn.battle_id,
                    &turn.action,
                    &turn.enemy_action,
                    &turn.outcome,
                ]
                .iter()
                .any(|value| value.trim().is_empty())
            {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    "Log giliran tidak valid.",
                ));
            }
        }
        Ok(())
    }
}

fn api_error(status: StatusCode, error: &'static str) -> ApiError {
    (status, Json(ErrorResponse { error }))
}

fn internal_error(error: impl std::fmt::Display) -> ApiError {
    eprintln!("{error}");
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Terjadi kesalahan server.",
    )
}

fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>, ApiError> {
    mutex.lock().map_err(internal_error)
}

fn migrate_schema(conn: &mut Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "foreign_keys", true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            name TEXT PRIMARY KEY,
            applied_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
        );",
    )?;
    for (name, sql) in [
        ("01_init.sql", include_str!("../../migrations/01_init.sql")),
        (
            "03_weather_and_battle.sql",
            include_str!("../../migrations/03_weather_and_battle.sql"),
        ),
    ] {
        let applied = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE name = ?1)",
            [name],
            |row| row.get::<_, bool>(0),
        )?;
        if !applied {
            tx.execute_batch(sql)?;
            tx.execute("INSERT INTO schema_migrations (name) VALUES (?1)", [name])?;
        }
    }
    tx.commit()
}

#[tokio::main]
async fn main() {
    let server_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let db_path = server_dir.join("game.db");
    let public_dir = server_dir.join("../public");
    let port = std::env::var("VECTOR_VALLEY_PORT").map_or(43104, |value| {
        value
            .parse::<u16>()
            .expect("VECTOR_VALLEY_PORT harus berupa nomor port")
    });
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
        .await
        .expect("Gagal membuka port");
    let port = listener.local_addr().unwrap().port();
    let mut conn = Connection::open(&db_path).expect("Gagal membuka game.db");
    migrate_schema(&mut conn).expect("Gagal menjalankan migrasi SQLite");

    let app = Router::new()
        .route("/api/login", post(login_or_register))
        .route("/api/progress", post(save_progress))
        .route("/api/battle-logs", get(battle_logs))
        .fallback_service(ServeDir::new(&public_dir))
        .with_state(Arc::new(AppState {
            db: Mutex::new(conn),
            sessions: Mutex::new(HashMap::new()),
            auth_slots: Semaphore::new(2),
        }));

    println!("Database SQLite: {}", db_path.display());
    println!("Folder statis: {}", public_dir.display());
    println!("Server berjalan di http://localhost:{port}");
    axum::serve(listener, app).await.unwrap();
}

fn session_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find_map(|(name, value)| (name == SESSION_COOKIE).then_some(value))
}

fn session_user(state: &AppState, headers: &HeaderMap) -> Result<i64, ApiError> {
    let sessions = lock(&state.sessions)?;
    session_token(headers)
        .and_then(|token| sessions.get(token))
        .filter(|session| session.expires_at > Instant::now())
        .map(|session| session.user_id)
        .ok_or_else(|| {
            api_error(
                StatusCode::UNAUTHORIZED,
                "Sesi berakhir. Silakan login kembali.",
            )
        })
}

fn find_user(conn: &Connection, username: &str) -> rusqlite::Result<Option<(i64, String)>> {
    conn.query_row(
        "SELECT id, password_hash FROM users WHERE username = ?1",
        [username],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

fn authenticate(
    db: &Mutex<Connection>,
    req: Credentials,
) -> Result<(i64, StateResponse), ApiError> {
    let username = req.username.trim();
    let existing = {
        let conn = lock(db)?;
        find_user(&conn, username).map_err(internal_error)?
    };
    let (user_id, stored_hash) = match existing {
        Some(user) => user,
        None => {
            let salt = SaltString::generate(&mut OsRng);
            let hash = Argon2::default()
                .hash_password(req.password.as_bytes(), &salt)
                .map_err(internal_error)?
                .to_string();
            let conn = lock(db)?;
            conn.execute(
                "INSERT INTO users (username, password_hash) VALUES (?1, ?2)
                 ON CONFLICT (username) DO NOTHING",
                params![username, hash],
            )
            .map_err(internal_error)?;
            find_user(&conn, username)
                .map_err(internal_error)?
                .ok_or_else(|| internal_error("Akun tidak ditemukan setelah registrasi"))?
        }
    };
    let parsed_hash = PasswordHash::new(&stored_hash).map_err(internal_error)?;
    match Argon2::default().verify_password(req.password.as_bytes(), &parsed_hash) {
        Ok(()) => (),
        Err(PasswordError::Password) => {
            return Err(api_error(
                StatusCode::UNAUTHORIZED,
                "Kata sandi untuk akun ini salah.",
            ));
        }
        Err(error) => return Err(internal_error(error)),
    }

    let mut conn = lock(db)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal_error)?;
    tx.execute(
        "INSERT INTO player_saves (user_id) VALUES (?1) ON CONFLICT (user_id) DO NOTHING",
        [user_id],
    )
    .map_err(internal_error)?;
    let response = read_progress(&tx, user_id).map_err(internal_error)?;
    tx.commit().map_err(internal_error)?;
    Ok((user_id, response))
}

async fn login_or_register(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<Credentials>,
) -> Result<(HeaderMap, Json<StateResponse>), ApiError> {
    if req.username.trim().is_empty() || req.password.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Nama pengguna dan kata sandi wajib diisi.",
        ));
    }
    let auth_state = Arc::clone(&state);
    let (user_id, response) = tokio::task::spawn_blocking(move || {
        let _permit = auth_state.auth_slots.try_acquire().map_err(|_| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Server sedang sibuk. Coba login lagi.",
            )
        })?;
        authenticate(&auth_state.db, req)
    })
    .await
    .map_err(internal_error)??;

    let mut random = [0; 32];
    OsRng.try_fill_bytes(&mut random).map_err(internal_error)?;
    let token = SaltString::encode_b64(&random)
        .map_err(internal_error)?
        .to_string();
    let cookie = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
        SESSION_TTL.as_secs(),
    );
    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).map_err(internal_error)?,
    );
    response_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));

    let mut sessions = lock(&state.sessions)?;
    let now = Instant::now();
    sessions.retain(|_, session| session.expires_at > now);
    if let Some(previous) = session_token(&headers) {
        sessions.remove(previous);
    }
    sessions.insert(
        token,
        Session {
            user_id,
            expires_at: now + SESSION_TTL,
        },
    );
    Ok((response_headers, Json(response)))
}

fn read_progress(conn: &Connection, user_id: i64) -> rusqlite::Result<StateResponse> {
    let weather = conn.query_row(
        "SELECT current_weather FROM player_saves WHERE user_id = ?1",
        [user_id],
        |row| row.get(0),
    )?;
    let mut stmt =
        conn.prepare("SELECT catch_id FROM player_catches WHERE user_id = ?1 ORDER BY catch_id")?;
    let catches = stmt
        .query_map([user_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(StateResponse {
        state: Progress { weather, catches },
    })
}

fn read_turn(row: &Row<'_>) -> rusqlite::Result<Turn> {
    Ok(Turn {
        battle_id: row.get(0)?,
        turn_no: row.get(1)?,
        encounter: row.get(2)?,
        action: row.get(3)?,
        enemy_action: row.get(4)?,
        player_hp: row.get(5)?,
        enemy_hp: row.get(6)?,
        outcome: row.get(7)?,
    })
}

async fn save_progress(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ProgressRequest>,
) -> Result<Json<StateResponse>, ApiError> {
    let user_id = session_user(&state, &headers)?;
    req.validate()?;
    tokio::task::spawn_blocking(move || persist_progress(&state.db, user_id, req))
        .await
        .map_err(internal_error)?
        .map(Json)
}

fn persist_progress(
    db: &Mutex<Connection>,
    user_id: i64,
    req: ProgressRequest,
) -> Result<StateResponse, ApiError> {
    let mut conn = lock(db)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal_error)?;
    if let Some(turn) = req.turn {
        let inserted = tx.execute(
            "INSERT INTO battle_logs
                (user_id, battle_id, turn_no, encounter, action, enemy_action, player_hp, enemy_hp, outcome)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (user_id, battle_id, turn_no) DO NOTHING",
            params![user_id, turn.battle_id, turn.turn_no, turn.encounter, turn.action,
                turn.enemy_action, turn.player_hp, turn.enemy_hp, turn.outcome],
        ).map_err(internal_error)?;
        if inserted == 0 {
            let saved_turn = tx.query_row(
                "SELECT battle_id, turn_no, encounter, action, enemy_action, player_hp, enemy_hp, outcome
                 FROM battle_logs WHERE user_id = ?1 AND battle_id = ?2 AND turn_no = ?3",
                params![user_id, turn.battle_id, turn.turn_no],
                read_turn,
            ).map_err(internal_error)?;
            if saved_turn != turn {
                return Err(api_error(
                    StatusCode::CONFLICT,
                    "Log untuk giliran ini sudah tersimpan.",
                ));
            }
            // A retried turn may carry an older weather value.
            let response = read_progress(&tx, user_id).map_err(internal_error)?;
            tx.commit().map_err(internal_error)?;
            return Ok(response);
        }
    }
    tx.execute(
        "UPDATE player_saves SET current_weather = ?1, updated_at = CURRENT_TIMESTAMP WHERE user_id = ?2",
        params![req.weather, user_id],
    ).map_err(internal_error)?;
    for id in req.catches {
        tx.execute(
            "INSERT INTO player_catches (user_id, catch_id) VALUES (?1, ?2)
             ON CONFLICT (user_id, catch_id) DO NOTHING",
            params![user_id, id],
        )
        .map_err(internal_error)?;
    }
    let response = read_progress(&tx, user_id).map_err(internal_error)?;
    tx.commit().map_err(internal_error)?;
    Ok(response)
}

async fn battle_logs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<([(header::HeaderName, &'static str); 1], Json<Vec<Turn>>), ApiError> {
    let user_id = session_user(&state, &headers)?;
    let logs = tokio::task::spawn_blocking(move || {
        let conn = lock(&state.db)?;
        let mut stmt = conn.prepare(
            "SELECT battle_id, turn_no, encounter, action, enemy_action, player_hp, enemy_hp, outcome
             FROM battle_logs WHERE user_id = ?1 ORDER BY id",
        ).map_err(internal_error)?;
        let rows = stmt.query_map([user_id], read_turn).map_err(internal_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(internal_error)
    })
    .await
    .map_err(internal_error)??;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(logs)))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------- helper ----------

    /// DB in-memory dengan migrasi asli + satu pemain (id 1) yang sudah punya baris player_saves.
    fn test_db() -> Mutex<Connection> {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate_schema(&mut conn).unwrap();
        add_player(&conn, 1, "uji-satu");
        Mutex::new(conn)
    }

    fn add_player(conn: &Connection, id: i64, name: &str) {
        conn.execute(
            "INSERT INTO users (id, username, password_hash) VALUES (?1, ?2, 'hash-uji')",
            params![id, name],
        )
        .unwrap();
        conn.execute("INSERT INTO player_saves (user_id) VALUES (?1)", [id])
            .unwrap();
    }

    fn turn(battle_id: &str, turn_no: i64) -> Turn {
        Turn {
            battle_id: battle_id.to_string(),
            turn_no,
            encounter: 1,
            action: "Serang".to_string(),
            enemy_action: "Bertahan".to_string(),
            player_hp: 18,
            enemy_hp: 12,
            outcome: "lanjut".to_string(),
        }
    }

    fn request(weather: i64, catches: &[i64], turn: Option<Turn>) -> ProgressRequest {
        ProgressRequest {
            weather,
            catches: catches.to_vec(),
            turn,
        }
    }

    /// ApiError tidak punya Debug, jadi unwrap() tidak bisa dipakai langsung.
    fn saved(result: Result<StateResponse, ApiError>) -> StateResponse {
        match result {
            Ok(response) => response,
            Err((status, _)) => panic!("persist_progress gagal dengan status {status}"),
        }
    }

    fn rejected(result: Result<StateResponse, ApiError>) -> (StatusCode, &'static str) {
        match result {
            Ok(_) => panic!("persist_progress seharusnya ditolak"),
            Err((status, Json(body))) => (status, body.error),
        }
    }

    fn count_logs(db: &Mutex<Connection>, user_id: i64) -> i64 {
        db.lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM battle_logs WHERE user_id = ?1",
                [user_id],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn stored_turns(db: &Mutex<Connection>, user_id: i64) -> Vec<Turn> {
        let conn = db.lock().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT battle_id, turn_no, encounter, action, enemy_action, player_hp, enemy_hp, outcome
                 FROM battle_logs WHERE user_id = ?1 ORDER BY id",
            )
            .unwrap();
        let rows = stmt.query_map([user_id], read_turn).unwrap();
        rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
    }

    fn progress(db: &Mutex<Connection>, user_id: i64) -> (i64, Vec<i64>) {
        let state = read_progress(&db.lock().unwrap(), user_id).unwrap().state;
        (state.weather, state.catches)
    }

    // ---------- tangkapan slime ----------

    #[test]
    fn captured_slimes_are_saved() {
        let db = test_db();
        let response = saved(persist_progress(&db, 1, request(0, &[1, 3], None)));
        assert_eq!(response.state.catches, vec![1, 3]);
        assert_eq!(progress(&db, 1).1, vec![1, 3]);
    }

    #[test]
    fn catches_accumulate_and_are_never_duplicated() {
        let db = test_db();
        saved(persist_progress(&db, 1, request(0, &[2], None)));
        // Simpan ulang id yang sama ditambah id baru: hasil terurut, tanpa duplikat.
        let response = saved(persist_progress(&db, 1, request(0, &[2, 1], None)));
        assert_eq!(response.state.catches, vec![1, 2]);
        let again = saved(persist_progress(&db, 1, request(0, &[1, 2], None)));
        assert_eq!(again.state.catches, vec![1, 2]);
    }

    #[test]
    fn catches_belong_to_their_own_account() {
        let db = test_db();
        add_player(&db.lock().unwrap(), 2, "uji-dua");
        saved(persist_progress(&db, 1, request(0, &[1], None)));
        assert_eq!(progress(&db, 1).1, vec![1]);
        assert!(progress(&db, 2).1.is_empty());
    }

    // ---------- cuaca ----------

    #[test]
    fn weather_is_saved_and_returned() {
        let db = test_db();
        assert_eq!(progress(&db, 1).0, 0, "cuaca awal harus 0");
        let response = saved(persist_progress(&db, 1, request(2, &[], None)));
        assert_eq!(response.state.weather, 2);
        assert_eq!(progress(&db, 1).0, 2);
    }

    #[test]
    fn weather_catches_and_turns_are_restored_after_restart() {
        // File sementara, bukan in-memory, supaya "restart server" benar-benar menutup dan membuka ulang DB.
        let path = std::env::temp_dir().join(format!(
            "vector_valley_restart_test_{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        {
            let mut conn = Connection::open(&path).unwrap();
            migrate_schema(&mut conn).unwrap();
            add_player(&conn, 1, "uji-restart");
            let db = Mutex::new(conn);
            saved(persist_progress(
                &db,
                1,
                request(1, &[3], Some(turn("duel-restart", 1))),
            ));
        } // koneksi ditutup = server berhenti

        let mut conn = Connection::open(&path).unwrap();
        migrate_schema(&mut conn).unwrap(); // server dijalankan lagi
        let db = Mutex::new(conn);
        assert_eq!(progress(&db, 1), (1, vec![3]));
        assert!(
            stored_turns(&db, 1) == vec![turn("duel-restart", 1)],
            "riwayat giliran harus sama setelah restart"
        );
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    // ---------- riwayat giliran ----------

    #[test]
    fn battle_turn_history_is_saved_in_order() {
        let db = test_db();
        saved(persist_progress(&db, 1, request(0, &[], Some(turn("duel-a", 1)))));
        let mut second = turn("duel-a", 2);
        second.action = "Bertahan".to_string();
        second.enemy_action = "Serang".to_string();
        second.player_hp = 15;
        second.enemy_hp = 12;
        saved(persist_progress(&db, 1, request(0, &[], Some(second))));

        let logs = stored_turns(&db, 1);
        assert_eq!(logs.len(), 2);
        assert!(logs[0] == turn("duel-a", 1), "giliran 1 harus tersimpan utuh");
        assert_eq!(logs[1].turn_no, 2);
        assert_eq!(logs[1].action, "Bertahan");
        assert_eq!(logs[1].enemy_action, "Serang");
        assert_eq!(logs[1].player_hp, 15);
        assert_eq!(logs[1].enemy_hp, 12);
    }

    #[test]
    fn a_new_turn_also_updates_weather_and_catches() {
        let db = test_db();
        let response = saved(persist_progress(
            &db,
            1,
            request(2, &[1], Some(turn("duel-b", 1))),
        ));
        assert_eq!(response.state.weather, 2);
        assert_eq!(response.state.catches, vec![1]);
        assert_eq!(count_logs(&db, 1), 1);
    }

    // ---------- kunci unik (battle_id, turn_no) ----------

    #[test]
    fn retrying_an_identical_turn_does_not_create_a_duplicate() {
        let db = test_db();
        saved(persist_progress(&db, 1, request(1, &[], Some(turn("duel-c", 1)))));
        for _ in 0..3 {
            let response = saved(persist_progress(
                &db,
                1,
                request(1, &[], Some(turn("duel-c", 1))),
            ));
            assert_eq!(response.state.weather, 1);
        }
        assert_eq!(count_logs(&db, 1), 1);
    }

    #[test]
    fn retried_turn_does_not_overwrite_newer_weather_with_an_older_value() {
        let db = test_db();
        saved(persist_progress(&db, 1, request(2, &[], Some(turn("duel-d", 1)))));
        // Retry membawa cuaca lama (0). Cuaca tersimpan harus tetap 2.
        let response = saved(persist_progress(
            &db,
            1,
            request(0, &[], Some(turn("duel-d", 1))),
        ));
        assert_eq!(response.state.weather, 2);
        assert_eq!(progress(&db, 1).0, 2);
    }

    #[test]
    fn conflicting_data_for_an_existing_turn_is_rejected() {
        let db = test_db();
        saved(persist_progress(&db, 1, request(0, &[], Some(turn("duel-e", 1)))));

        let mut tampered = turn("duel-e", 1);
        tampered.enemy_hp = 0;
        tampered.outcome = "menang".to_string();
        let (status, message) = rejected(persist_progress(
            &db,
            1,
            request(0, &[], Some(tampered)),
        ));
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(message, "Log untuk giliran ini sudah tersimpan.");

        // Catatan asli tidak berubah dan tidak ada baris tambahan.
        assert!(
            stored_turns(&db, 1) == vec![turn("duel-e", 1)],
            "catatan asli tidak boleh berubah"
        );
    }

    #[test]
    fn a_rejected_conflict_does_not_change_weather_or_catches() {
        let db = test_db();
        saved(persist_progress(&db, 1, request(1, &[1], Some(turn("duel-f", 1)))));

        let mut tampered = turn("duel-f", 1);
        tampered.player_hp = 99;
        let (status, _) = rejected(persist_progress(
            &db,
            1,
            request(2, &[1, 2, 3], Some(tampered)),
        ));
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(progress(&db, 1), (1, vec![1]));
    }

    #[test]
    fn every_field_of_a_turn_is_compared_for_conflicts() {
        let db = test_db();
        saved(persist_progress(&db, 1, request(0, &[], Some(turn("duel-g", 1)))));
        let variants: Vec<Box<dyn Fn(&mut Turn)>> = vec![
            Box::new(|t| t.encounter = 2),
            Box::new(|t| t.action = "Bertahan".to_string()),
            Box::new(|t| t.enemy_action = "Serang".to_string()),
            Box::new(|t| t.player_hp += 1),
            Box::new(|t| t.enemy_hp += 1),
            Box::new(|t| t.outcome = "kalah".to_string()),
        ];
        for change in variants {
            let mut other = turn("duel-g", 1);
            change(&mut other);
            let (status, _) = rejected(persist_progress(&db, 1, request(0, &[], Some(other))));
            assert_eq!(status, StatusCode::CONFLICT);
        }
        assert_eq!(count_logs(&db, 1), 1);
    }

    #[test]
    fn the_unique_key_is_per_user_battle_and_turn() {
        let db = test_db();
        add_player(&db.lock().unwrap(), 2, "uji-dua");
        saved(persist_progress(&db, 1, request(0, &[], Some(turn("duel-h", 1)))));
        // battle_id yang sama + turn_no yang sama, tetapi pemain lain: boleh.
        saved(persist_progress(&db, 2, request(0, &[], Some(turn("duel-h", 1)))));
        // pemain sama, turn_no berbeda: boleh.
        saved(persist_progress(&db, 1, request(0, &[], Some(turn("duel-h", 2)))));
        // pemain sama, turn_no sama, battle_id berbeda: boleh.
        saved(persist_progress(&db, 1, request(0, &[], Some(turn("duel-i", 1)))));
        assert_eq!(count_logs(&db, 1), 3);
        assert_eq!(count_logs(&db, 2), 1);
    }

    #[test]
    fn database_itself_blocks_a_duplicate_turn_key() {
        // Lapisan terakhir: UNIQUE di migrasi menolak INSERT langsung tanpa ON CONFLICT.
        let db = test_db();
        saved(persist_progress(&db, 1, request(0, &[], Some(turn("duel-j", 1)))));
        let result = db.lock().unwrap().execute(
            "INSERT INTO battle_logs
                (user_id, battle_id, turn_no, encounter, action, enemy_action, player_hp, enemy_hp, outcome)
             VALUES (1, 'duel-j', 1, 1, 'Serang', 'Serang', 1, 1, 'lanjut')",
            [],
        );
        assert!(result.is_err());
        assert_eq!(count_logs(&db, 1), 1);
    }

    // ---------- migrasi ----------

    #[test]
    fn migrations_are_recorded_and_not_applied_twice() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate_schema(&mut conn).unwrap();
        migrate_schema(&mut conn).unwrap(); // "restart": tidak boleh error atau menggandakan
        let names: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT name FROM schema_migrations ORDER BY name")
                .unwrap();
            let rows = stmt.query_map([], |row| row.get(0)).unwrap();
            rows.collect::<rusqlite::Result<_>>().unwrap()
        };
        assert_eq!(names, vec!["01_init.sql", "03_weather_and_battle.sql"]);
    }
}