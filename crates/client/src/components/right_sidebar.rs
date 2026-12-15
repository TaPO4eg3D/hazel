use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    App, Entity, IntoElement, ParentElement as _, RenderOnce, Styled, Window,
    base::StyledExt,
    component::{
        Icon, Sizable as _, Size,
        button::{Button, ButtonVariants as _},
        label::Label,
        scroll::ScrollableElement,
    },
    div, px,
};
use rpc::models::auth::UserInfo;

use crate::{assets::IconName, components::connection_state::ServerConnectionState};

pub type ConnectedClients = Rc<RefCell<Vec<UserInfo>>>;

#[derive(IntoElement)]
pub struct RightSidebar {
    state: Entity<ServerConnectionState>,
}

impl RightSidebar {
    pub fn new(state: &Entity<ServerConnectionState>) -> Self {
        Self {
            state: state.clone(),
        }
    }
}

impl RenderOnce for RightSidebar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let connected_users = {
            let state = self.state.read(cx);

            state.connected_clients.values().map(|username| {
                div()
                    .flex()
                    .items_center()
                    .child(Icon::new(IconName::User).mr_2().with_size(Size::Medium))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(Label::new(username.clone()).mt(px(0.5))),
                    )
            })
        };

        div()
            .p_3()
            .w_full()
            .v_flex()
            .child(Label::new("Connected users").text_sm().font_semibold())
            .child(
                div()
                    .w_full()
                    .ml_3()
                    .mt_3()
                    .v_flex()
                    .gap_1()
                    .children(connected_users)
                    .overflow_scrollbar(),
            )
            .child(
                Button::new("disconnect-btn")
                    .mt_2()
                    .label("Disconnect")
                    .danger(),
            )
    }
}
