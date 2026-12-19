use std::sync::{Arc, RwLock};

use rpc::server::{RpcRouter, serve};

use crate::{
    config::Config,
    state::{ConnectionState, ConnectionStateInner, init_state},
    streaming::open_udp_socket,
};

pub mod api;
pub mod config;
pub mod entity;
pub mod state;
pub mod streaming;

pub async fn start_server(config: Config) {
    let state = init_state().await;
    state
        .create_channels_from_config(&config)
        .await
        .expect("Failed to create configured channels");

    let router = RpcRouter::new(state.clone(), move |writer| {
        ConnectionState(Arc::new(RwLock::new(ConnectionStateInner {
            user: None,
            active_voice_channel: None,
            active_stream: None,
            lost_connection: None,
            disconnected: false,
            writer,
        })))
    });

    let router = crate::api::auth::register(router);
    let router = crate::api::users::register(router);
    let router = crate::api::voice_channels::register(router);

    let tcp_addr = config.tcp_addr.clone();
    tokio::spawn(async move {
        serve(
            &tcp_addr,
            router,
            |app_state, connection_state, disconnect_info| {
                // This function runs when TCP connection is closed
                println!("Connection closed: {disconnect_info:?}");

                Box::pin(async move {
                    let conn_state = connection_state
                        .read::<()>()
                        .ok()
                        .map(|value| value.clone());

                    if let Some(conn_state) = conn_state {
                        if conn_state.disconnected {
                            conn_state.disconnect(&app_state.clone()).await;
                        } else {
                            conn_state.lost_connection(&app_state.clone()).await
                        }
                    }
                })
            },
        )
        .await;
    });

    tokio::spawn(async move {
        open_udp_socket(state, &config.udp_addr).await.unwrap();
    })
    .await
    .unwrap();
}
