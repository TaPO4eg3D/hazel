use sea_orm::{entity::prelude::*, sea_query::value::prelude::chrono};

#[sea_orm::model]
#[derive(Clone, Debug, DeriveEntityModel)]
#[sea_orm(table_name = "connection_history")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,

    pub ip: String,
    pub name: String,

    pub timestamp: chrono::DateTime<chrono::Utc>,
}

impl ActiveModelBehavior for ActiveModel {}
