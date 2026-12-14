use std::rc::Rc;

use gpui_kit::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, RenderOnce, Styled as _, VisualContext, Window,
    base::{
        Disableable as _, StyledExt as _,
        input::{InputEvent, InputState},
    },
    component::{
        ActiveTheme as _, Icon, WindowExt as _,
        button::{Button, ButtonVariants as _},
        input::Input,
        label::Label,
        separator::Separator,
    },
    div,
    prelude::FluentBuilder as _,
};
use rpc::{
    client::ClientConnection,
    models::{
        auth::{
            GetSessionKey, GetSessionKeyError, GetSessionKeyPayload, GetSessionKeyResponse,
            LoginError, LoginPayload,
        },
        common::{APIError, RPCMethod},
        markers::UserId,
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set};

use crate::{
    assets::IconName,
    components::connection_state::RpcConnectionInfo,
    db::{DBConnectionManager, entity::registry},
    gpui_tokio::Tokio,
};

pub struct ConnectionInfoRaw {
    pub username: String,
    pub password: String,

    pub server_address: String,
    pub session_key: Option<Vec<u8>>,
}

pub struct ConnectionInfo {
    pub username: Entity<InputState>,
    pub password: Entity<InputState>,

    pub server_address: Entity<InputState>,
    pub session_key: Option<Vec<u8>>,
}

impl ConnectionInfo {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let username = cx.new(|cx| InputState::new(window, cx));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let server_address =
            cx.new(|cx| InputState::new(window, cx).default_value("127.0.0.1".to_string()));

        ConnectionInfo {
            username,
            password,
            server_address,
            session_key: None,
        }
    }

    pub fn is_valid(&self, cx: &App) -> bool {
        let username = self.username.read(cx).value();
        let password = self.password.read(cx).value();
        let server_address = self.server_address.read(cx).value();

        !username.is_empty() && !password.is_empty() && !server_address.is_empty()
    }
}

type OnClickCallback = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct LoginScreen {
    is_connecting: bool,

    connection_info: Entity<ConnectionInfo>,
    on_click: Option<OnClickCallback>,
}

enum ConnectionResult {
    NewUser,
    ExistingAcount,
    Failed(String),
}

impl LoginScreen {
    pub fn new(connection_info: Entity<ConnectionInfo>) -> Self {
        Self {
            connection_info,

            on_click: None,
            is_connecting: false,
        }
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }

    pub fn is_connecting(mut self, value: bool) -> Self {
        self.is_connecting = value;
        self
    }
}

impl RenderOnce for LoginScreen {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let create_input = |state: &Entity<InputState>| {
            Input::new(state)
                .border_1()
                .rounded_md()
                .disabled(self.is_connecting)
        };

        let info = self.connection_info.read(cx);

        // Background container
        div()
            .id("login-card")
            .flex()
            .items_center()
            .justify_center()
            .h_full()
            .child(
                // Card
                div()
                    .w_96()
                    .border_1()
                    .rounded_lg()
                    .border_color(cx.theme().secondary_active)
                    .child(
                        // Card Content
                        div()
                            .p_4()
                            .child(
                                Label::new("HAZEL")
                                    .mt_4()
                                    .text_center()
                                    .text_xl()
                                    .font_bold(),
                            )
                            .child(
                                Label::new(
                                    "Enter any credentials if you're logging for the first time. \
                                Account will be created automatically",
                                )
                                .mt_4()
                                .mb_4()
                                .text_center()
                                .text_xs(),
                            )
                            .child(
                                div()
                                    .mb_2()
                                    .child(Label::new("Username").text_xs())
                                    .child(create_input(&info.username)),
                            )
                            .child(
                                div()
                                    .child(Label::new("Password").text_xs())
                                    .child(create_input(&info.password)),
                            )
                            .child(Separator::horizontal().mt_4().mb_4())
                            .child(
                                div()
                                    .mb_2()
                                    .child(Label::new("Server IP").text_xs())
                                    .child(create_input(&info.server_address)),
                            )
                            .child(
                                Button::new("login-btn")
                                    .mt_4()
                                    .label("Login")
                                    .primary()
                                    .disabled(!info.is_valid(cx))
                                    .loading(self.is_connecting)
                                    .loading_icon(Icon::new(IconName::Loader))
                                    .when(self.is_connecting, |this| this.label("Connecting..."))
                                    .when_some(self.on_click.clone(), |this, on_click| {
                                        this.on_click(move |ev, window, cx| {
                                            on_click(ev, window, cx)
                                        })
                                    }),
                            )
                            .child(
                                Button::new("disconnect-btn")
                                    .mt_2()
                                    .label("Disconnect")
                                    .danger()
                                    .disabled(!self.is_connecting)
                                    .when_some(self.on_click, |this, on_click| {
                                        let on_click = on_click.clone();

                                        this.on_click(move |ev, window, cx| {
                                            on_click(ev, window, cx)
                                        })
                                    }),
                            ),
                    ),
            )
    }
}
