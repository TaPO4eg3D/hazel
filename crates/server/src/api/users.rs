use rpc::{
    models::{
        auth::UserInfo,
        common::{APIResult, RPCMethod as _},
        markers::UserId,
        users::{Disconnect, GetConnectedUsers},
    },
    register_endpoints,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::{
    api::common::{DbErrReponseCompat, RPCHandle},
    entity::user,
    state::{AppRouter, AppState, ConnectionState},
};

// TODO: Will be very slow with lots of users but it's fine for now
impl RPCHandle for GetConnectedUsers {
    async fn handle(
        app_state: AppState,
        _connection_state: ConnectionState,
        _req: (),
    ) -> APIResult<Vec<UserInfo>, Self::ResponseError> {
        let connected_clients = app_state
            .connected_clients
            .iter()
            .map(|client| client.key().value);

        let users = user::Entity::find()
            .filter(user::Column::Id.is_in(connected_clients))
            .all(&app_state.db)
            .await
            .map_err(|err| err.into_api_error())?;

        Ok(users
            .into_iter()
            .filter_map(|user| {
                let connected_client = app_state
                    .connected_clients
                    .iter()
                    .find(|client| client.key().value == user.id)?;

                let connection_state = connected_client.0.read().unwrap();

                Some(UserInfo {
                    id: UserId::new(user.id),
                    username: user.username,
                    lost_connection: connection_state.lost_connection.is_some(),
                })
            })
            .collect())
    }
}

impl RPCHandle for Disconnect {
    async fn handle(
        _app_state: AppState,
        connection_state: ConnectionState,
        _req: (),
    ) -> APIResult<(), Self::ResponseError> {
        let mut state = connection_state.write()?;
        state.disconnected = true;

        // Notifications will be send once the TCP connection is closed
        Ok(())
    }
}

pub fn register(router: AppRouter) -> AppRouter {
    register_endpoints!(router, GetConnectedUsers, Disconnect)
}
