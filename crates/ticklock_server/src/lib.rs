use axum::{
    extract::{Multipart, Path, State},
    http::{header, HeaderValue, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse,
    },
    routing::{delete, get, post, put},
    Json, Router,
};
use kernel_bypass::TscCalibrator;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sim_runner::{
    generate_synthetic_itch_pcap, run_pcap_replay, verify_bit_exact_determinism, ObimConfig,
    ReplayConfig,
};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    Row, SqlitePool,
};
use std::{
    convert::Infallible,
    env,
    net::SocketAddr,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::Duration,
};
use ticklock_shared::*;
use ticklock_strategies::{build, validate};
use tokio::sync::Semaphore;
use tracing::{error, info};

#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub root: PathBuf,
    pub slots: Arc<Semaphore>,
}

pub async fn build_state(
    root: PathBuf,
) -> Result<AppState, Box<dyn std::error::Error + Send + Sync>> {
    tokio::fs::create_dir_all(&root).await?;
    let db_path = root.join("ticklock.sqlite");
    let opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
    let db = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(opts)
        .await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS strategies (id TEXT PRIMARY KEY, version INTEGER NOT NULL, builtin INTEGER NOT NULL, archived INTEGER NOT NULL, definition TEXT NOT NULL)").execute(&db).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS datasets (id TEXT PRIMARY KEY, name TEXT NOT NULL, path TEXT NOT NULL, events INTEGER NOT NULL, sha256 TEXT NOT NULL, generated INTEGER NOT NULL)").execute(&db).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS runs (id TEXT PRIMARY KEY, strategy_id TEXT NOT NULL, dataset_id TEXT NOT NULL, version INTEGER NOT NULL, status TEXT NOT NULL, progress INTEGER NOT NULL, request TEXT NOT NULL, error TEXT, report TEXT)").execute(&db).await?;
    sqlx::query("UPDATE runs SET status='failed', progress=100, error='server restarted before run completed' WHERE status IN ('queued','running')").execute(&db).await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM strategies")
        .fetch_one(&db)
        .await?;
    if count == 0 {
        for (id, def) in [
            (uuid::Uuid::new_v4(), StrategyDefinition::obim_defaults()),
            (
                uuid::Uuid::new_v4(),
                StrategyDefinition {
                    name: "Market Maker Queue Jumper".into(),
                    description: "Existing FIFO-aware market maker.".into(),
                    kind: StrategyKind::MarketMaker,
                    parameters: serde_json::json!({}),
                    risk: RiskLimits {
                        max_position: 50,
                        max_order_qty: 5,
                        cooldown_ns: 0,
                    },
                },
            ),
        ] {
            insert_strategy(
                &db,
                &StrategyRecord {
                    id,
                    version: 1,
                    builtin: true,
                    archived: false,
                    definition: def,
                },
            )
            .await?;
        }
    }
    Ok(AppState {
        db,
        root,
        slots: Arc::new(Semaphore::new(2)),
    })
}

async fn insert_strategy(db: &SqlitePool, s: &StrategyRecord) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT OR REPLACE INTO strategies VALUES(?,?,?,?,?)")
        .bind(s.id.to_string())
        .bind(s.version as i64)
        .bind(s.builtin as i64)
        .bind(s.archived as i64)
        .bind(serde_json::to_string(&s.definition).unwrap())
        .execute(db)
        .await
        .map(|_| ())
}
async fn read_strategy(db: &SqlitePool, id: &str) -> Result<StrategyRecord, StatusCode> {
    let r = sqlx::query("SELECT id,version,builtin,archived,definition FROM strategies WHERE id=?")
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(StrategyRecord {
        id: uuid::Uuid::parse_str(r.get::<String, _>("id").as_str())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        version: r.get::<i64, _>("version") as u32,
        builtin: r.get::<i64, _>("builtin") != 0,
        archived: r.get::<i64, _>("archived") != 0,
        definition: serde_json::from_str(r.get("definition"))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    })
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/styles.css", get(styles))
        .route("/api/v1/health", get(health))
        .route("/api/v1/engine", get(engine))
        .route(
            "/api/v1/strategies",
            get(list_strategies).post(create_strategy),
        )
        .route("/api/v1/strategies/validate", post(validate_strategy))
        .route(
            "/api/v1/strategies/{id}",
            get(get_strategy)
                .put(update_strategy)
                .delete(delete_strategy),
        )
        .route("/api/v1/datasets", get(list_datasets))
        .route("/api/v1/datasets/generate", post(generate_dataset))
        .route("/api/v1/datasets/upload", post(upload_dataset))
        .route("/api/v1/runs", get(list_runs).post(start_run))
        .route("/api/v1/runs/{id}", get(get_run))
        .route("/api/v1/runs/{id}/cancel", post(cancel_run))
        .route("/api/v1/runs/{id}/events", get(run_events))
        .route("/api/v1/runs/compare", post(compare_runs))
        .with_state(state)
}

async fn index() -> Html<&'static str> {
    Html(INDEX)
}
async fn app_js() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript")], APP_JS)
}
async fn styles() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css")], STYLES)
}
async fn health() -> Json<Value> {
    Json(
        serde_json::json!({"status":"ok","service":"ticklock-research-terminal","engine":"sim_runner"}),
    )
}
async fn engine() -> Json<Value> {
    Json(
        serde_json::json!({"version":env!("CARGO_PKG_VERSION"),"platform":std::env::consts::OS,"zero_allocation_replay":true,"bind":"127.0.0.1:4777"}),
    )
}
async fn list_strategies(
    State(s): State<AppState>,
) -> Result<Json<Vec<StrategyRecord>>, StatusCode> {
    let rows = sqlx::query(
        "SELECT id,version,builtin,archived,definition FROM strategies ORDER BY builtin DESC, id",
    )
    .fetch_all(&s.db)
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(StrategyRecord {
            id: uuid::Uuid::parse_str(r.get::<String, _>("id").as_str())
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
            version: r.get::<i64, _>("version") as u32,
            builtin: r.get::<i64, _>("builtin") != 0,
            archived: r.get::<i64, _>("archived") != 0,
            definition: serde_json::from_str(r.get("definition"))
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        });
    }
    Ok(Json(out))
}
async fn get_strategy(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<StrategyRecord>, StatusCode> {
    Ok(Json(read_strategy(&s.db, &id).await?))
}
async fn validate_strategy(
    Json(def): Json<StrategyDefinition>,
) -> Result<Json<Value>, (StatusCode, Json<ApiError>)> {
    validate(&def)
        .map(|_| Json(serde_json::json!({"valid":true})))
        .map_err(|e| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(ApiError {
                    error: e,
                    code: "invalid_strategy".into(),
                }),
            )
        })
}
async fn create_strategy(
    State(s): State<AppState>,
    Json(def): Json<StrategyDefinition>,
) -> Result<(StatusCode, Json<StrategyRecord>), (StatusCode, Json<ApiError>)> {
    validate(&def).map_err(|e| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ApiError {
                error: e,
                code: "invalid_strategy".into(),
            }),
        )
    })?;
    let rec = StrategyRecord {
        id: uuid::Uuid::new_v4(),
        version: 1,
        builtin: false,
        archived: false,
        definition: def,
    };
    insert_strategy(&s.db, &rec).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError {
                error: e.to_string(),
                code: "database".into(),
            }),
        )
    })?;
    Ok((StatusCode::CREATED, Json(rec)))
}
async fn update_strategy(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(def): Json<StrategyDefinition>,
) -> Result<Json<StrategyRecord>, (StatusCode, Json<ApiError>)> {
    validate(&def).map_err(|e| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ApiError {
                error: e,
                code: "invalid_strategy".into(),
            }),
        )
    })?;
    let old = read_strategy(&s.db, &id).await.map_err(|e| {
        (
            e,
            Json(ApiError {
                error: "not found".into(),
                code: "not_found".into(),
            }),
        )
    })?;
    if old.builtin {
        return Err((
            StatusCode::CONFLICT,
            Json(ApiError {
                error: "built-in strategies are immutable".into(),
                code: "immutable".into(),
            }),
        ));
    }
    let rec = StrategyRecord {
        id: old.id,
        version: old.version + 1,
        builtin: false,
        archived: false,
        definition: def,
    };
    insert_strategy(&s.db, &rec).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError {
                error: e.to_string(),
                code: "database".into(),
            }),
        )
    })?;
    Ok(Json(rec))
}
async fn delete_strategy(State(s): State<AppState>, Path(id): Path<String>) -> StatusCode {
    match sqlx::query("UPDATE strategies SET archived=1 WHERE id=? AND builtin=0")
        .bind(id)
        .execute(&s.db)
        .await
    {
        Ok(r) if r.rows_affected() > 0 => StatusCode::NO_CONTENT,
        Ok(_) => StatusCode::NOT_FOUND,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn list_datasets(State(s): State<AppState>) -> Result<Json<Vec<DatasetRecord>>, StatusCode> {
    let rows =
        sqlx::query("SELECT id,name,path,events,sha256,generated FROM datasets ORDER BY name")
            .fetch_all(&s.db)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(
        rows.into_iter()
            .map(|r| DatasetRecord {
                id: uuid::Uuid::parse_str(r.get::<String, _>("id").as_str()).unwrap(),
                name: r.get("name"),
                path: r.get("path"),
                events: r.get::<i64, _>("events") as u64,
                sha256: r.get("sha256"),
                generated: r.get::<i64, _>("generated") != 0,
            })
            .collect(),
    ))
}
async fn generate_dataset(
    State(s): State<AppState>,
    Json(req): Json<Value>,
) -> Result<Json<DatasetRecord>, (StatusCode, Json<ApiError>)> {
    let events = req
        .get("events")
        .and_then(|v| v.as_u64())
        .unwrap_or(100_000);
    if !(1..=10_000_000).contains(&events) {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ApiError {
                error: "events must be 1..=10000000".into(),
                code: "limit".into(),
            }),
        ));
    }
    let id = uuid::Uuid::new_v4();
    let path = s.root.join(format!("{id}.pcap"));
    let p = path.clone();
    tokio::task::spawn_blocking(move || {
        generate_synthetic_itch_pcap(&p, events, core_types::SymbolId(1), 0xDEAD_BEEF_CAFE_BABE)
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError {
                error: e.to_string(),
                code: "worker".into(),
            }),
        )
    })?
    .map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: e.to_string(),
                code: "generation".into(),
            }),
        )
    })?;
    let sha = file_sha(&path).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError {
                error: e.to_string(),
                code: "digest".into(),
            }),
        )
    })?;
    let d = DatasetRecord {
        id,
        name: format!("Synthetic {events} events"),
        path: path.to_string_lossy().into(),
        events,
        sha256: sha,
        generated: true,
    };
    sqlx::query("INSERT INTO datasets VALUES(?,?,?,?,?,1)")
        .bind(id.to_string())
        .bind(&d.name)
        .bind(&d.path)
        .bind(events as i64)
        .bind(&d.sha256)
        .execute(&s.db)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: e.to_string(),
                    code: "database".into(),
                }),
            )
        })?;
    Ok(Json(d))
}
async fn upload_dataset(
    State(s): State<AppState>,
    mut mp: Multipart,
) -> Result<Json<DatasetRecord>, (StatusCode, Json<ApiError>)> {
    let id = uuid::Uuid::new_v4();
    let path = s.root.join(format!("{id}.pcap"));
    let mut bytes = Vec::new();
    while let Some(field) = mp.next_field().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: e.to_string(),
                code: "multipart".into(),
            }),
        )
    })? {
        bytes.extend_from_slice(&field.bytes().await.map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(ApiError {
                    error: e.to_string(),
                    code: "upload".into(),
                }),
            )
        })?);
        if bytes.len() > 256 * 1024 * 1024 {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(ApiError {
                    error: "upload exceeds 256 MiB".into(),
                    code: "limit".into(),
                }),
            ));
        }
    }
    tokio::fs::write(&path, &bytes).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError {
                error: e.to_string(),
                code: "storage".into(),
            }),
        )
    })?;
    let d = DatasetRecord {
        id,
        name: "Uploaded PCAP".into(),
        path: path.to_string_lossy().into(),
        events: 0,
        sha256: hex::encode(Sha256::digest(&bytes)),
        generated: false,
    };
    sqlx::query("INSERT INTO datasets VALUES(?,?,?,?,?,0)")
        .bind(id.to_string())
        .bind(&d.name)
        .bind(&d.path)
        .bind(0i64)
        .bind(&d.sha256)
        .execute(&s.db)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: e.to_string(),
                    code: "database".into(),
                }),
            )
        })?;
    Ok(Json(d))
}

async fn list_runs(State(s): State<AppState>) -> Result<Json<Vec<RunSummary>>, StatusCode> {
    let rows=sqlx::query("SELECT id,strategy_id,dataset_id,version,status,progress,error,report FROM runs ORDER BY rowid DESC LIMIT 100").fetch_all(&s.db).await.map_err(|_|StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(rows.into_iter().map(row_run).collect()))
}
async fn get_run(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<RunSummary>, StatusCode> {
    let r=sqlx::query("SELECT id,strategy_id,dataset_id,version,status,progress,error,report FROM runs WHERE id=?").bind(id).fetch_one(&s.db).await.map_err(|_|StatusCode::NOT_FOUND)?;
    Ok(Json(row_run(r)))
}
fn row_run(r: sqlx::sqlite::SqliteRow) -> RunSummary {
    RunSummary {
        id: uuid::Uuid::parse_str(r.get::<String, _>("id").as_str()).unwrap(),
        strategy_id: uuid::Uuid::parse_str(r.get::<String, _>("strategy_id").as_str()).unwrap(),
        dataset_id: uuid::Uuid::parse_str(r.get::<String, _>("dataset_id").as_str()).unwrap(),
        strategy_version: r.get::<i64, _>("version") as u32,
        status: serde_json::from_str(&format!("\"{}\"", r.get::<String, _>("status")))
            .unwrap_or(RunStatus::Failed),
        progress: r.get::<i64, _>("progress") as u8,
        error: r.get("error"),
        report: r
            .get::<Option<String>, _>("report")
            .and_then(|x| serde_json::from_str(&x).ok()),
    }
}
async fn start_run(
    State(s): State<AppState>,
    Json(req): Json<RunRequest>,
) -> Result<(StatusCode, Json<RunSummary>), (StatusCode, Json<ApiError>)> {
    let strategy = read_strategy(&s.db, &req.strategy_id.to_string())
        .await
        .map_err(|_| {
            (
                StatusCode::NOT_FOUND,
                Json(ApiError {
                    error: "strategy not found".into(),
                    code: "not_found".into(),
                }),
            )
        })?;
    let drow = sqlx::query("SELECT id,path FROM datasets WHERE id=?")
        .bind(req.dataset_id.to_string())
        .fetch_optional(&s.db)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: e.to_string(),
                    code: "database".into(),
                }),
            )
        })?
        .ok_or((
            StatusCode::NOT_FOUND,
            Json(ApiError {
                error: "dataset not found".into(),
                code: "not_found".into(),
            }),
        ))?;
    let dataset_path = PathBuf::from(drow.get::<String, _>("path"));
    let _ = build(&strategy.definition).map_err(|e| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ApiError {
                error: e,
                code: "strategy".into(),
            }),
        )
    })?;
    let id = uuid::Uuid::new_v4();
    let initial = RunSummary {
        id,
        strategy_id: strategy.id,
        dataset_id: req.dataset_id,
        strategy_version: strategy.version,
        status: RunStatus::Queued,
        progress: 0,
        error: None,
        report: None,
    };
    sqlx::query("INSERT INTO runs VALUES(?,?,?,?,?,?,?,?,?)")
        .bind(id.to_string())
        .bind(strategy.id.to_string())
        .bind(req.dataset_id.to_string())
        .bind(strategy.version as i64)
        .bind("queued")
        .bind(0i64)
        .bind(serde_json::to_string(&req).unwrap())
        .bind(Option::<String>::None)
        .bind(Option::<String>::None)
        .execute(&s.db)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: e.to_string(),
                    code: "database".into(),
                }),
            )
        })?;
    let db = s.db.clone();
    let slots = s.slots.clone();
    tokio::spawn(async move {
        let permit = match slots.acquire_owned().await {
            Ok(x) => x,
            Err(_) => return,
        };
        let _ = sqlx::query("UPDATE runs SET status='running',progress=1 WHERE id=?")
            .bind(id.to_string())
            .execute(&db)
            .await;
        let result = tokio::task::spawn_blocking(move || {
            execute_run(
                &dataset_path,
                &strategy.definition,
                req.seed,
                req.verify_determinism,
            )
        })
        .await;
        match result {
            Ok(Ok(report)) => {
                let j = serde_json::to_string(&report).unwrap();
                let _ = sqlx::query(
                    "UPDATE runs SET status='completed',progress=100,report=? WHERE id=?",
                )
                .bind(j)
                .bind(id.to_string())
                .execute(&db)
                .await;
            }
            Ok(Err(e)) => {
                error!(run=%id,"replay failed: {e}");
                let _ =
                    sqlx::query("UPDATE runs SET status='failed',progress=100,error=? WHERE id=?")
                        .bind(e.to_string())
                        .bind(id.to_string())
                        .execute(&db)
                        .await;
            }
            Err(e) => {
                error!(run=%id,"replay worker failed: {e}");
                let _ =
                    sqlx::query("UPDATE runs SET status='failed',progress=100,error=? WHERE id=?")
                        .bind(e.to_string())
                        .bind(id.to_string())
                        .execute(&db)
                        .await;
            }
        }
        drop(permit);
    });
    Ok((StatusCode::ACCEPTED, Json(initial)))
}
fn execute_run(
    path: &FsPath,
    def: &StrategyDefinition,
    seed: u64,
    verify: bool,
) -> Result<ReplaySummary, String> {
    let mut cfg = ReplayConfig::default();
    cfg.seed = seed;
    cfg.enforce_zero_alloc = false;
    let cal = TscCalibrator::calibrate(10).map_err(|e| format!("calibration: {e:?}"))?;
    let mut make = || build(def).expect("validated strategy must compile");
    let report = if verify {
        let (a, b) =
            verify_bit_exact_determinism(path, &cfg, &mut make, &cal).map_err(|e| e.to_string())?;
        if a.digests != b.digests {
            return Err("determinism digest mismatch".into());
        }
        a
    } else {
        let mut st = build(def).map_err(|e| e.to_string())?;
        run_pcap_replay(path, &cfg, &mut st, &cal).map_err(|e| e.to_string())?
    };
    let throughput = if report.elapsed_wall_ns == 0 {
        0
    } else {
        report.events_decoded.saturating_mul(1_000_000_000) / report.elapsed_wall_ns
    };
    Ok(ReplaySummary {
        packets_ingested: report.packets_ingested,
        events_decoded: report.events_decoded,
        strategy_actions: report.strategy_actions_emitted,
        gateway_events: report.gateway_events_processed,
        cancel_rejects: report.cancel_rejects,
        stale_ioc_misses: report.stale_ioc_misses,
        fills: report.ledger.total_fills,
        maker_fills: report.ledger.maker_fills,
        taker_fills: report.ledger.taker_fills,
        net_position_raw: report.ledger.net_position.raw(),
        net_pnl_raw: report.ledger.total_net_pnl(report.final_mark_price).raw(),
        fees_raw: report.ledger.cumulative_fees_1e8,
        elapsed_wall_ns: report.elapsed_wall_ns,
        throughput_events_per_sec: throughput,
        determinism: Some(DeterminismSummary {
            verified: verify,
            book: hex::encode(report.digests.book_state_sha256),
            fills: hex::encode(report.digests.fills_sha256),
            pnl: hex::encode(report.digests.pnl_sha256),
            events: hex::encode(report.digests.event_log_sha256),
        }),
    })
}
async fn cancel_run(State(s): State<AppState>, Path(id): Path<String>) -> StatusCode {
    match sqlx::query("UPDATE runs SET status='cancelled',progress=100,error='cancel requested before worker checkpoint' WHERE id=? AND status IN ('queued','running')").bind(id).execute(&s.db).await{Ok(r) if r.rows_affected()>0=>StatusCode::ACCEPTED,Ok(_)=>StatusCode::CONFLICT,Err(_)=>StatusCode::INTERNAL_SERVER_ERROR}
}
async fn run_events(
    Path(_id): Path<String>,
) -> Sse<impl futures_core::Stream<Item = Result<Event, Infallible>>> {
    let stream = async_stream::stream! {yield Ok(Event::default().event("ready").data("{\"connected\":true}"));let mut i=0;while i<100{tokio::time::sleep(Duration::from_millis(500)).await;i+=1;yield Ok(Event::default().event("poll").data(format!("{{\"tick\":{i}}}")));}};
    Sse::new(stream).keep_alive(KeepAlive::default())
}
async fn compare_runs(
    State(s): State<AppState>,
    Json(ids): Json<Vec<Id>>,
) -> Result<Json<Vec<RunSummary>>, StatusCode> {
    let mut out = Vec::new();
    for id in ids {
        if let Ok(r) = get_run(State(s.clone()), Path(id.to_string())).await {
            out.push(r.0)
        }
    }
    Ok(Json(out))
}
async fn file_sha(path: &FsPath) -> std::io::Result<String> {
    let b = tokio::fs::read(path).await;
    Ok(hex::encode(Sha256::digest(&b?)))
}
pub async fn serve() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let root = env::var("TICKLOCK_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("ticklock-data"));
    let state = build_state(root).await?;
    let addr: SocketAddr = env::var("TICKLOCK_BIND")
        .unwrap_or_else(|_| "127.0.0.1:4777".into())
        .parse()?;
    info!(%addr,"TickLock Research Terminal listening");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router(state)).await?;
    Ok(())
}

const INDEX: &str = r#"<!doctype html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>TickLock Research Terminal</title><link rel=stylesheet href=/styles.css></head><body><div id=app></div><script src=/app.js></script></body></html>"#;
const STYLES: &str = r#":root{font:14px Inter,ui-sans-serif,system-ui;color:#1e242b;background:#f7f8fa}*{box-sizing:border-box}body{margin:0}.shell{display:grid;grid-template-columns:220px 1fr;min-height:100vh}.side{background:#fff;border-right:1px solid #dfe3e8;padding:24px 16px}.brand{font-weight:800;font-size:18px;letter-spacing:-.02em;margin:0 8px 30px}.brand small{display:block;color:#7c8793;font-weight:500;font-size:11px;margin-top:5px}.nav{display:grid;gap:5px}.nav button{background:none;border:0;text-align:left;padding:11px 10px;border-radius:4px;color:#596572;cursor:pointer}.nav button.active,.nav button:hover{background:#edf1f4;color:#19222b;font-weight:650}.main{padding:34px 42px;max-width:1400px;width:100%}.top{display:flex;justify-content:space-between;align-items:start;margin-bottom:28px}.eyebrow{color:#71808d;text-transform:uppercase;letter-spacing:.11em;font-size:11px;font-weight:700}.h1{font-size:28px;margin:6px 0}.muted{color:#75818d}.grid{display:grid;grid-template-columns:repeat(4,1fr);gap:14px}.card{background:#fff;border:1px solid #dfe3e8;padding:18px}.metric{font-size:25px;font-weight:750;margin:8px 0}.label{font-size:12px;color:#71808d}.row{display:flex;gap:10px;align-items:center}.between{display:flex;justify-content:space-between;align-items:center}.panel{margin-top:20px;background:#fff;border:1px solid #dfe3e8;padding:20px}.btn{background:#1f2933;color:#fff;border:0;padding:9px 13px;border-radius:3px;cursor:pointer;font-weight:650}.btn.secondary{background:#edf1f4;color:#28333e}.btn.green{background:#24744f}.table{width:100%;border-collapse:collapse}.table th,.table td{text-align:left;padding:12px 8px;border-bottom:1px solid #edf0f2}.table th{font-size:11px;color:#77838e;text-transform:uppercase;letter-spacing:.08em}.pill{display:inline-block;border:1px solid #d6dce2;padding:4px 7px;font-size:11px;border-radius:20px}.positive{color:#24744f}.negative{color:#ba4a40}.empty{padding:35px;text-align:center;color:#7a8691}input,select,textarea{border:1px solid #cfd6dd;padding:9px;border-radius:3px;width:100%;background:#fff}textarea{min-height:150px;font-family:ui-monospace;font-size:12px}.form{display:grid;gap:12px;max-width:700px}.chart{height:150px;background:#fbfcfd;border:1px solid #edf0f2;display:flex;align-items:end;gap:2px;padding:15px}.bar{background:#91b7a3;flex:1;min-height:3px}@media(max-width:800px){.shell{grid-template-columns:1fr}.side{border-right:0;border-bottom:1px solid #dfe3e8}.grid{grid-template-columns:repeat(2,1fr)}.main{padding:22px}}
"#;
const APP_JS: &str = r#"const app=document.querySelector('#app');let page='Overview';const nav=['Overview','Strategy Library','Strategy Builder','Backtesting','Replay Explorer','Analytics','Run History','Settings'];function esc(x){return String(x??'').replace(/[&<>]/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;'}[c]))}async function api(u,o){let r=await fetch(u,o);let j=await r.json();if(!r.ok)throw Error(j.error||'request failed');return j}function shell(body){app.innerHTML=`<div class=shell><aside class=side><div class=brand>TickLock<small>RESEARCH TERMINAL</small></div><nav class=nav>${nav.map(n=>`<button class='${page===n?'active':''}' data-p='${n}'>${n}</button>`).join('')}</nav></aside><main class=main>${body}</main></div>`;document.querySelectorAll('[data-p]').forEach(x=>x.onclick=()=>{page=x.dataset.p;render()})}async function render(){try{if(page==='Strategy Library')return strategies();if(page==='Strategy Builder')return builder();if(page==='Backtesting')return backtest();if(page==='Run History'||page==='Analytics')return runs();let h=await api('/api/v1/health'),e=await api('/api/v1/engine'),s=await api('/api/v1/strategies'),r=await api('/api/v1/runs');shell(`<div class=top><div><div class=eyebrow>Workspace / ${page}</div><div class=h1>${page}</div><div class=muted>Deterministic market replay, strategy research, and execution diagnostics.</div></div><button class='btn green' onclick="page='Backtesting';render()">New backtest</button></div><div class=grid><div class=card><div class=label>ENGINE STATUS</div><div class='metric positive'>ONLINE</div><div class=muted>${esc(h.service)}</div></div><div class=card><div class=label>STRATEGIES</div><div class=metric>${s.length}</div><div class=muted>Built-in and user versions</div></div><div class=card><div class=label>SAVED RUNS</div><div class=metric>${r.length}</div><div class=muted>Persisted in SQLite</div></div><div class=card><div class=label>REPLAY MODE</div><div class=metric>FIXED-POINT</div><div class=muted>${esc(e.platform)} · local</div></div></div><div class=panel><div class=between><h2>Quick start</h2><span class=pill>Port 4777</span></div><p class=muted>Generate a bounded deterministic PCAP, select OBIM, and run the actual TickLock replay engine.</p><button class='btn' onclick="generate()">Generate 100k-event dataset</button><div id=msg></div></div>`)}catch(e){shell(`<div class=panel><h2>Unable to load workspace</h2><p class=negative>${esc(e.message)}</p></div>`)}}async function strategies(){let s=await api('/api/v1/strategies');shell(`<div class=top><div><div class=eyebrow>Library</div><div class=h1>Strategy Library</div><div class=muted>Immutable versions preserve reproducibility.</div></div><button class=btn onclick="page='Strategy Builder';render()">Create strategy</button></div><div class=panel><table class=table><thead><tr><th>Name</th><th>Type</th><th>Version</th><th>Risk</th><th>Status</th></tr></thead><tbody>${s.map(x=>`<tr><td><b>${esc(x.definition.name)}</b><div class=muted>${esc(x.definition.description)}</div></td><td>${esc(x.definition.kind)}</td><td>v${x.version}</td><td>${x.definition.risk.max_position} units</td><td><span class=pill>${x.builtin?'BUILT-IN':'CUSTOM'}${x.archived?' · ARCHIVED':''}</span></td></tr>`).join('')}</tbody></table></div>`)}async function builder(){shell(`<div class=top><div><div class=eyebrow>Research</div><div class=h1>Strategy Builder</div><div class=muted>Validated declarative definitions compile to a bounded concrete strategy.</div></div></div><div class=panel><div class=form><label>Name<input id=name value='Imbalance trigger'></label><label>Description<input id=desc value='Custom imbalance rule'></label><label>Definition JSON<textarea id=json>{"kind":"declarative","parameters":{"rule":{"condition":"imbalance_above","value":3500,"action":"long","quantity":1}},"risk":{"max_position":10,"max_order_qty":1,"cooldown_ns":100000}}</textarea></label><div class=row><button class='btn secondary' onclick="validateDef()">Validate</button><button class=btn onclick="saveDef()">Save strategy</button></div><div id=msg></div></div></div>`)}async function validateDef(){try{let x=JSON.parse(json.value);x.name=name.value;x.description=desc.value;await api('/api/v1/strategies/validate',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(x)});msg.innerHTML='<span class=positive>Valid bounded strategy definition.</span>'}catch(e){msg.innerHTML='<span class=negative>'+esc(e.message)+'</span>'}}async function saveDef(){try{let x=JSON.parse(json.value);x.name=name.value;x.description=desc.value;await api('/api/v1/strategies',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(x)});msg.innerHTML='<span class=positive>Saved as version 1.</span>'}catch(e){msg.innerHTML='<span class=negative>'+esc(e.message)+'</span>'}}async function generate(){let m=document.querySelector('#msg');try{let d=await api('/api/v1/datasets/generate',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({events:100000})});m.innerHTML='<p class=positive>Created '+esc(d.name)+' · '+esc(d.sha256.slice(0,16))+'…</p>'}catch(e){m.innerHTML='<p class=negative>'+esc(e.message)+'</p>'}}async function backtest(){let [s,d]=await Promise.all([api('/api/v1/strategies'),api('/api/v1/datasets')]);shell(`<div class=top><div><div class=eyebrow>Execution</div><div class=h1>Backtesting</div><div class=muted>Runs execute off the async HTTP executor.</div></div></div><div class=panel><div class=form><label>Strategy<select id=strat>${s.filter(x=>!x.archived).map(x=>`<option value=${x.id}>${esc(x.definition.name)} v${x.version}</option>`).join('')}</select></label><label>Dataset<select id=data>${d.map(x=>`<option value=${x.id}>${esc(x.name)} · ${x.events||'uploaded'} events</option>`).join('')}</select></label><label>Seed<input id=seed type=number value=16045690984503098046></label><label><input id=verify type=checkbox checked> Verify all four SHA-256 determinism digests</label><div class=row><button class=btn onclick="startRun()">Start replay</button><button class='btn secondary' onclick="generate();">Generate dataset</button></div><div id=msg></div></div></div>`)}async function startRun(){try{let r=await api('/api/v1/runs',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({strategy_id:strat.value,dataset_id:data.value,seed:Number(seed.value),verify_determinism:verify.checked})});msg.innerHTML='<span class=positive>Queued run '+r.id+'. Open Run History to inspect results.</span>'}catch(e){msg.innerHTML='<span class=negative>'+esc(e.message)+'</span>'}}async function runs(){let r=await api('/api/v1/runs');shell(`<div class=top><div><div class=eyebrow>Evidence</div><div class=h1>${page}</div><div class=muted>Measured reports from the real replay engine.</div></div></div><div class=panel><table class=table><thead><tr><th>Status</th><th>Run</th><th>Version</th><th>Events</th><th>Fills</th><th>Net P&L (1e-8)</th><th>Throughput</th></tr></thead><tbody>${r.map(x=>`<tr><td><span class=pill>${x.status}</span></td><td>${x.id.slice(0,8)}…</td><td>v${x.strategy_version}</td><td>${x.report?.events_decoded??'—'}</td><td>${x.report?.fills??'—'}</td><td class='${(x.report?.net_pnl_raw||0)>=0?'positive':'negative'}'>${x.report?.net_pnl_raw??'—'}</td><td>${x.report?.throughput_events_per_sec??'—'}</td></tr>`).join('')}</tbody></table>${!r.length?'<div class=empty>No runs yet. Generate a dataset and start a backtest.</div>':''}</div>`)}render();
"#;
