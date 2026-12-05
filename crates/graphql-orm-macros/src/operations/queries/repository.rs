use proc_macro2::TokenStream;
use quote::quote;

use super::QueryContext;

pub(in crate::operations) struct RepositoryKeyMethodsInput<'a> {
    pub(in crate::operations) pk_type_ty: &'a syn::Type,
    pub(in crate::operations) pool_type: &'a TokenStream,
    pub(in crate::operations) key_type: &'a syn::Ident,
    pub(in crate::operations) has_composite_primary_key: bool,
}

pub(in crate::operations) fn repository_key_methods(
    context: &QueryContext<'_>,
    input: RepositoryKeyMethodsInput<'_>,
) -> TokenStream {
    let RepositoryKeyMethodsInput {
        pk_type_ty,
        pool_type,
        key_type,
        has_composite_primary_key,
    } = input;
    let QueryContext {
        backend_marker,
        entity_name_lit,
        ..
    } = *context;
    let find_by_id_method = if has_composite_primary_key {
        quote! {}
    } else {
        quote! {
            #[allow(clippy::ptr_arg)]
            pub async fn find_by_id(
                db: &::graphql_orm::db::Database<#backend_marker>,
                id: &#pk_type_ty,
            ) -> ::graphql_orm::Result<::std::option::Option<Self>> {
                Self::find_by_key(db, id).await
            }
        }
    };
    let get_by_id_method = if has_composite_primary_key {
        quote! {}
    } else {
        quote! {
            pub async fn get(pool: &#pool_type, id: &#pk_type_ty) -> ::graphql_orm::Result<::std::option::Option<Self>> {
                Self::get_by_key(pool, id).await
            }
        }
    };
    quote! {
        #find_by_id_method

        pub async fn find_by_key(
            db: &::graphql_orm::db::Database<#backend_marker>,
            key: &#key_type,
        ) -> ::graphql_orm::Result<::std::option::Option<Self>> {
            ::graphql_orm::__private::repository_write::__find_by_key::<Self, #backend_marker>(
                db,
                #entity_name_lit,
                &Self::__gom_key_where_clause(),
                Self::__gom_key_values(key),
            )
            .await
        }

        #get_by_id_method

        pub async fn get_by_key(pool: &#pool_type, key: &#key_type) -> ::graphql_orm::Result<::std::option::Option<Self>> {
            ::graphql_orm::graphql::orm::EntityQuery::<Self, #backend_marker>::new()
                .where_values(&Self::__gom_key_where_clause(), Self::__gom_key_values(key))
                .fetch_one(pool)
                .await
        }
    }
}
