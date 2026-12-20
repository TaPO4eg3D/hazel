use rpc_macros::{RPCNotification, rpc_method};
use serde::{Deserialize, Serialize};

use crate::models::{
    auth::UserInfo,
    markers::{UserId, VoiceChannelId},
};

#[rpc_method]
pub struct GetConnectedUsers {
    request: (),
    response: Vec<UserInfo>,
    error: (),
}

#[rpc_method]
pub struct Disconnect {
    request: (),
    response: (),
    error: (),
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub enum UserConnectionUpdateMessage {
    Connected(UserInfo),
    LostConnection((UserId, Option<VoiceChannelId>)),
    RecoveredConnection((UserId, Option<VoiceChannelId>)),
    Disconnected,
}

#[derive(Serialize, Deserialize, Debug, Clone, RPCNotification)]
pub struct UserConnectionUpdate {
    pub user_id: UserId,
    pub message: UserConnectionUpdateMessage,
}
