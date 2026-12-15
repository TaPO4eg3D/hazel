use sea_orm::entity::prelude::*;

#[sea_orm::model]
#[derive(Clone, Debug, DeriveEntityModel)]
#[sea_orm(table_name = "device_settings")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub name: String,

    pub input_volume: f32,
    pub output_volume: f32,
}

impl ActiveModelBehavior for ActiveModel {}
