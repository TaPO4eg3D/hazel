use rpc_macros::{RPCNotification, rpc_method};
use serde::{Deserialize, Serialize};

use crate::models::{auth::UserInfo, markers::UserId};

#[rpc_method]
pub struct GetConnectedUsers {
    request: (),
    response: Vec<UserInfo>,
    error: (),
}

#[derive(Serialize, Deserialize, Debug)]
pub enum UserConnectionUpdateMessage {
    UserConnected(UserInfo),
    UserDisconnected,
}

#[derive(Serialize, Deserialize, Debug, RPCNotification)]
pub struct UserConnectionUpdate {
    pub user_id: UserId,
    pub message: UserConnectionUpdateMessage,
}
