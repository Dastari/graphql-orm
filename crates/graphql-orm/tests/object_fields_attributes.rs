//! Handwritten options must reach async-graphql alongside the ORM field name.
#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

#[path = "support/graphql_case.rs"]
mod graphql_case;

use graphql_case::field_name;
use graphql_orm::async_graphql::{
    Context, EmptyMutation, EmptySubscription, Guard, Result, SDLExportOptions, Schema, value,
};
use graphql_orm::graphql::federation::federation_authenticated;
use graphql_orm::prelude::*;

struct Deny;

impl Guard for Deny {
    async fn check(&self, _: &Context<'_>) -> Result<()> {
        Err("denied by guard".into())
    }
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
#[graphql_orm(object_fields)]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
}

#[graphql_object_fields]
impl Record {
    #[graphql(guard = "Deny")]
    async fn guarded_value(&self) -> Result<bool> {
        Ok(true)
    }

    #[graphql(name = "customName", guard = "Deny")]
    async fn renamed_value(&self) -> Result<bool> {
        Ok(true)
    }

    #[graphql(directive = federation_authenticated::apply())]
    async fn authenticated_value(&self) -> Result<bool> {
        Ok(true)
    }

    #[graphql(cache_control(private))]
    async fn private_value(&self) -> Result<bool> {
        Ok(true)
    }

    #[graphql(tag = "internal")]
    async fn tagged_value(&self) -> Result<bool> {
        Ok(true)
    }

    #[graphql(visible = false)]
    async fn hidden_value(&self) -> Result<bool> {
        Ok(true)
    }

    #[graphql(inaccessible)]
    #[graphql(tag = "restricted")]
    async fn restricted_value(&self) -> Result<bool> {
        Ok(true)
    }
}

#[tokio::test]
async fn handwritten_fields_keep_guards_cache_control_and_visibility() {
    let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    let schema = Schema::build(Record { id: "1".into() }, EmptyMutation, EmptySubscription)
        .data(db)
        .finish();

    for name in [field_name("guardedValue"), "customName"] {
        let response = schema.execute(format!("{{ {name} }}")).await;
        assert_eq!(response.errors.len(), 1);
        assert_eq!(response.errors[0].message, "denied by guard");
    }

    let response = schema
        .execute(format!("{{ result: {} }}", field_name("privateValue")))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(response.data, value!({"result": true}));
    assert!(!response.cache_control.public);

    let response = schema
        .execute("{ __type(name: \"Record\") { fields { name } } }")
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().unwrap();
    let fields = data["__type"]["fields"].as_array().unwrap();
    assert!(
        fields
            .iter()
            .any(|f| f["name"] == field_name("privateValue"))
    );
    assert!(
        !fields
            .iter()
            .any(|f| f["name"] == field_name("hiddenValue"))
    );
}

#[test]
fn federation_sdl_keeps_handwritten_field_directives() {
    let schema = Schema::build(Record { id: "1".into() }, EmptyMutation, EmptySubscription)
        .enable_federation()
        .finish();
    let sdl = schema.sdl_with_options(SDLExportOptions::new().federation());
    for (field, directive) in [
        ("authenticatedValue", "@federation__authenticated"),
        ("taggedValue", r#"@tag(name: "internal")"#),
        ("restrictedValue", "@inaccessible"),
        ("restrictedValue", r#"@tag(name: "restricted")"#),
    ] {
        let prefix = format!("{}:", field_name(field));
        assert!(
            sdl.lines()
                .any(|line| line.trim_start().starts_with(&prefix) && line.contains(directive)),
            "{sdl}"
        );
    }
}
