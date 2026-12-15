use gpui_kit::{
    AppContext, Context, Entity, IntoElement, ParentElement as _, Render, Styled, Window,
    base::StyledExt as _,
    component::{
        resizable::{h_resizable, resizable_panel},
        separator::Separator,
    },
    div, px,
};
use rpc::{client::ClientConnection, models::markers::UserId};

use crate::components::{
    call_room::CallRoom,
    chat_state::ChatState,
    collapsable_card::CollapsableCardState,
    connection_state::{RpcConnectionInfo, ServerConnectionState},
    left_sidebar::{
        ControlPanel, text_channels::TextChannelsComponent, voice_channels::VoiceChannelsComponent,
    },
    right_sidebar::RightSidebar,
};

pub struct WorkspaceScreen {
    chat: Entity<ChatState>,
    streaming: Entity<ServerConnectionState>,

    text_card: Entity<CollapsableCardState>,
    voice_card: Entity<CollapsableCardState>,
}

impl WorkspaceScreen {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        user_id: UserId,
        connection: ClientConnection,
        connection_info: RpcConnectionInfo,
    ) -> Self {
        let chat = cx.new(|cx| ChatState::new(window, cx));
        let connection_state =
            cx.new(|cx| ServerConnectionState::new(cx, user_id, connection, connection_info));

        let text_card = cx.new(|_| CollapsableCardState::new(true));
        let voice_card = cx.new(|_| CollapsableCardState::new(false));

        connection_state.update(cx, |this, cx| {
            this.fetch_voice_channels(cx);
            cx.spawn(this.fetch_connected_clients()).detach();

            this.watch_voice_channel_updates(cx);
            this.watch_streaming_state_updates(cx);
            cx.spawn(this.watch_connected_clients_updates()).detach();
        });

        Self {
            chat,
            streaming: connection_state,

            text_card,
            voice_card,
        }
    }
}

impl Render for WorkspaceScreen {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        h_resizable("my-layout")
            .on_resize(|state, _window, cx| {
                // Handle resize event
                // You can read the panel sizes from the state.
                let state = state.read(cx);
                let _sizes = state.sizes();
            })
            .child(
                resizable_panel().size_range(px(288.)..px(384.)).child(
                    div()
                        .size_full()
                        .v_flex()
                        .child(TextChannelsComponent::new(&self.text_card, &self.chat))
                        .child(Separator::horizontal().mx_3())
                        .child(VoiceChannelsComponent::new(
                            &self.voice_card,
                            &self.streaming,
                        ))
                        .child(Separator::horizontal().mx_3().mt_auto())
                        .child(ControlPanel::new(&self.streaming)),
                ),
            )
            .child(
                div()
                    .v_flex()
                    .size_full()
                    .child(CallRoom::new(&self.streaming))
                    .into_any_element(),
            )
            .child(
                resizable_panel()
                    .size_range(px(254.)..px(288.))
                    .child(RightSidebar::new(&self.streaming)),
            )
    }
}
