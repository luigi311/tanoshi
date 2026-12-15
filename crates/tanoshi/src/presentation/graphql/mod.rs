pub mod catalogue;
pub mod categories;
pub mod chapter;
pub mod common;
pub mod downloads;
pub mod guard;
pub mod library;
pub mod loader;
pub mod manga;
pub mod notification;
pub mod recent;
pub mod schema;
pub mod source;
pub mod status;
pub mod tracking;
pub mod user;

use std::time::Duration;

use crate::{
    domain::services::user::UserService,
    infrastructure::{auth, config::Config, domain::repositories::user::UserRepositoryImpl},
};
use async_graphql::{
    Data, ServerError,
    http::{ALL_WEBSOCKET_PROTOCOLS, GraphQLPlaygroundConfig, playground_source},
};
use async_graphql_axum::{GraphQLProtocol, GraphQLRequest, GraphQLResponse, GraphQLWebSocket};
use axum::{
    extract::{
        Extension, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    response::{Html, IntoResponse, Response},
};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::oneshot;

use self::schema::TanoshiSchema;

use super::token::Token;

/// Closes a connection whose session has ended ("Unauthorized" in the
/// `graphql-transport-ws` protocol).
const SESSION_ENDED: u16 = 4401;

pub async fn graphql_handler(
    token: Token,
    Extension(config): Extension<Config>,
    Extension(users): Extension<UserService<UserRepositoryImpl>>,
    Extension(schema): Extension<TanoshiSchema>,
    req: GraphQLRequest,
) -> GraphQLResponse {
    let mut req = req.into_inner();

    match auth::authenticate(&config.secret, &users, &token.0).await {
        Ok(Some(claims)) => req = req.data(claims),
        Ok(None) => {}
        // Not the same as being signed out, which makes clients drop the token.
        Err(error) => {
            error!("cannot check a session: {error}");
            let error = ServerError::new("cannot check the session", None);
            return async_graphql::Response::from_errors(vec![error]).into();
        }
    }

    schema.execute(req).await.into()
}

pub async fn graphql_playground() -> impl IntoResponse {
    Html(playground_source(
        GraphQLPlaygroundConfig::new("/graphql").subscription_endpoint("/ws"),
    ))
}

pub async fn graphql_ws_handler(
    Extension(config): Extension<Config>,
    Extension(users): Extension<UserService<UserRepositoryImpl>>,
    Extension(schema): Extension<TanoshiSchema>,
    protocol: GraphQLProtocol,
    websocket: WebSocketUpgrade,
) -> Response {
    websocket
        .protocols(ALL_WEBSOCKET_PROTOCOLS)
        .on_upgrade(move |socket| serve_websocket(socket, config, users, schema, protocol))
}

/// Serves a connection until the client leaves or its session ends.
async fn serve_websocket(
    socket: WebSocket,
    config: Config,
    users: UserService<UserRepositoryImpl>,
    schema: TanoshiSchema,
    protocol: GraphQLProtocol,
) {
    #[derive(Deserialize)]
    struct Payload {
        token: String,
    }

    let (mut sink, stream) = socket.split();
    let (session_tx, session_rx) = oneshot::channel();
    let connection = GraphQLWebSocket::new_with_pair(&mut sink, stream, schema, protocol)
        .on_connection_init(|value| async move {
            let Ok(payload) = serde_json::from_value::<Payload>(value) else {
                return Err("Token is required".into());
            };
            let mut data = Data::default();
            if let Some((claims, ended)) =
                auth::authenticate_connection(config.secret, users, payload.token).await?
            {
                data.insert(claims);
                let _ = session_tx.send(ended);
            }
            Ok(data)
        })
        .serve();
    let session_ended = async {
        match session_rx.await {
            Ok(ended) => ended.await,
            // Not signed in, so there is no session to end.
            Err(_) => std::future::pending().await,
        }
    };

    tokio::select! {
        () = connection => return,
        () = session_ended => {}
    }
    let close = Message::Close(Some(CloseFrame {
        code: SESSION_ENDED,
        reason: "session ended".into(),
    }));
    // A client that stopped reading must not keep the connection.
    let _ = tokio::time::timeout(Duration::from_secs(5), sink.send(close)).await;
}
