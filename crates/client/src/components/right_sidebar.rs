use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    App, ClickEvent, Entity, IntoElement, ParentElement as _, RenderOnce, Styled, Window,
    base::StyledExt,
    component::{
        ActiveTheme as _, Icon, Sizable as _, Size,
        button::{Button, ButtonVariants as _},
        label::Label,
        scroll::ScrollableElement,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use rpc::models::auth::UserInfo;

use crate::{assets::IconName, components::connection_state::ServerConnectionState};

pub type ConnectedClients = Rc<RefCell<Vec<UserInfo>>>;
type OnDisconnectCallback = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct RightSidebar {
    state: Entity<ServerConnectionState>,
    on_disconnect: Option<OnDisconnectCallback>,
}

impl RightSidebar {
    pub fn new(state: &Entity<ServerConnectionState>) -> Self {
        Self {
            state: state.clone(),
            on_disconnect: None,
        }
    }

    pub fn on_disconnect(
        mut self,
        on_disconnect: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_disconnect = Some(Box::new(on_disconnect));
        self
    }
}

impl RenderOnce for RightSidebar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let connected_users = {
            let state = self.state.read(cx);

            state.connected_clients.values().map(|client| {
                div()
                    .flex()
                    .items_center()
                    .child({
                        let mut icon = Icon::new(if client.lost_connection {
                            IconName::WarnSign
                        } else {
                            IconName::User
                        })
                        .mr_2()
                        .with_size(Size::Medium);

                        if client.lost_connection {
                            icon = icon.text_color(cx.theme().warning);
                        }

                        icon
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(Label::new(client.name.clone()).mt(px(0.5))),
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
                    .icon(Icon::new(IconName::Unplug))
                    .label("Disconnect")
                    .danger()
                    .when_some(self.on_disconnect, |this, on_disconnect| {
                        this.on_click(on_disconnect)
                    }),
            )
    }
}
