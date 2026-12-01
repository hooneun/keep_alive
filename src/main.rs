use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, prelude::FromRow};

#[derive(Clone)]
struct AppState {
    db: PgPool,
}

fn main() {
    dotenvy::dotenv().ok();

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run())
        .unwrap();
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let database_url = std::env::var("DATABASE_URL").unwrap();

    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect(&database_url)
        .await?;

    let state = AppState { db: pool };

    let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await.unwrap();

    let app = app().with_state(state);

    axum::serve(listener, app).await.unwrap();

    Ok(())
}

fn app() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        .route("/users", get(get_users))
        .route("/users", post(create_user))
}

async fn health(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    let (status, message) = match sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.db)
        .await
    {
        Ok(_) => (StatusCode::OK, "Hello, World!"),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "Database unavailable"),
    };

    (status, Json(json!({ "message": message })))
}

#[derive(Debug, Serialize, FromRow)]
struct User {
    id: i64,
    name: String,
    email: String,
}

#[derive(Debug, Deserialize)]
struct CreateUser {
    name: String,
    email: String,
}

async fn create_user(
    State(state): State<AppState>,
    Json(payload): Json<CreateUser>,
) -> Result<(StatusCode, Json<User>), (StatusCode, Json<Value>)> {
    let user = sqlx::query_as::<_, User>(
        r#"
        INSERT INTO users (name, email) VALUES ($1, $2)
        ON CONFLICT (email) DO NOTHING
        RETURNING id, name, email
        "#,
    )
    .bind(&payload.name)
    .bind(&payload.email)
    .fetch_optional(&state.db)
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "message": "Failed to create user" })),
        )
    })?
    .ok_or_else(|| {
        (
            StatusCode::CONFLICT,
            Json(json!({ "message": "Email already exists" })),
        )
    })?;

    Ok((StatusCode::CREATED, Json(user)))
}

async fn get_users(State(state): State<AppState>) -> Result<Json<Vec<User>>, StatusCode> {
    let users = sqlx::query_as::<_, User>("SELECT id, name, email FROM users ORDER BY id DESC")
        .fetch_all(&state.db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(users))
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{Body, to_bytes},
        http::{Method, Request, StatusCode, header::CONTENT_TYPE},
    };
    use serde_json::{Value, json};
    use sqlx::PgPool;
    use tower::ServiceExt;

    use crate::app;

    async fn json_body(response: axum::response::Response) -> Value {
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");

        let body = to_bytes(response.into_body(), 4096).await.unwrap();

        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn get_health_returns_json_when_database_is_unavailable() {
        let request = Request::builder()
            .method(Method::GET)
            .uri("/health")
            .body(Body::empty())
            .unwrap();

        let db = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://test:test@127.0.0.1:1/test")
            .unwrap();
        db.close().await;

        let state = crate::AppState { db };

        let response = app().with_state(state).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");

        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body, json!({ "message": "Database unavailable" }));
    }

    #[sqlx::test]
    async fn get_users_returns_list(db: PgPool) {
        let id: i64 =
            sqlx::query_scalar("INSERT INTO users (name, email) VALUES ($1, $2) RETURNING id")
                .bind("List User")
                .bind("list@example.com")
                .fetch_one(&db)
                .await
                .unwrap();

        let request = Request::get("/users").body(Body::empty()).unwrap();
        let response = app()
            .with_state(crate::AppState { db: db })
            .oneshot(request)
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json_body(response).await,
            json!([{ "id": id, "name": "List User", "email": "list@example.com"}])
        )
    }

    #[sqlx::test]
    async fn post_users_creates_user_and_duplicate(db: PgPool) {
        let router = app().with_state(crate::AppState { db });
        let payload = json!({ "name" : "New User", "email": "new@example.com"});
        let post_request = || {
            Request::post("/users")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap()
        };

        let created = router.clone().oneshot(post_request()).await.unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
        let user = json_body(created).await;
        assert!(user["id"].as_i64().is_some());
        assert_eq!(user["name"], payload["name"]);
        assert_eq!(user["email"], payload["email"]);

        let duplicate = router.oneshot(post_request()).await.unwrap();
        assert_eq!(duplicate.status(), StatusCode::CONFLICT);
        assert_eq!(
            json_body(duplicate).await,
            json!({ "message": "Email already exists"})
        );
    }
}
