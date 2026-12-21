use std::time::Duration;

use gpui_kit::{
    AppContext, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render, Styled,
    Window,
    base::StyledExt as _,
    component::{
        resizable::{h_resizable, resizable_panel},
        separator::Separator,
    },
    div, px,
};
use rpc::{
    client::ClientConnection,
    models::{common::RPCMethod, markers::UserId, users::Disconnect},
};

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

impl EventEmitter<()> for WorkspaceScreen {}

impl WorkspaceScreen {
    pub fn new(
        user_id: UserId,
        connection: ClientConnection,
        connection_info: RpcConnectionInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let chat = cx.new(|cx| ChatState::new(window, cx));
        let connection_state = cx
            .new(|cx| ServerConnectionState::new(user_id, connection, connection_info, window, cx));

        let text_card = cx.new(|_| CollapsableCardState::new(true));
        let voice_card = cx.new(|_| CollapsableCardState::new(false));

        Self {
            chat,
            streaming: connection_state,

            text_card,
            voice_card,
        }
    }
}

impl Render for WorkspaceScreen {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .child(resizable_panel().size_range(px(254.)..px(288.)).child(
                // TODO: Disable disonnect button during the process of disconnection
                RightSidebar::new(&self.streaming).on_disconnect(cx.listener(
                    |this, _ev, _window, cx| {
                        let rpc = this.streaming.read_with(cx, |this, _cx| this.rpc.clone());

                        cx.spawn(async move |this, cx| {
                            // TODO: "execute" function should accept an optional timeout
                            tokio::select! {
                                _ = Disconnect::execute(&rpc, &()) => {},
                                _ = smol::Timer::after(Duration::from_millis(200)) => {},
                            };

                            this.update(cx, |_this, cx| {
                                cx.emit(());
                            })
                            .ok();
                        })
                        .detach();
                    },
                )),
            ))
    }
}
