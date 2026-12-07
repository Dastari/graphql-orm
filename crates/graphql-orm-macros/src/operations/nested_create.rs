use crate::backend::BackendKind;
use crate::entity::is_option_type;
use crate::entity::{
    EntityMetadata, FieldMetadata, parse_field_metadata, relation_column_identity,
};
use crate::naming::graphql_field_name;
use crate::relations::classify_relation_value_type;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Field, Ident};

pub(super) struct Declaration {
    pub(super) keys: Vec<(Ident, syn::Type)>,
    relations: Vec<Relation>,
    pub(super) child_columns: Vec<String>,
    pub(super) child_tenant: Option<usize>,
    pub(super) child_owner: Option<usize>,
}

struct Relation {
    field: Ident,
    graphql_name: String,
    target: Ident,
    from: Vec<Ident>,
    to: Vec<String>,
    tenant_index: Option<usize>,
    owner_index: Option<usize>,
}

impl Declaration {
    pub(super) fn parse(
        fields: &syn::punctuated::Punctuated<Field, syn::Token![,]>,
        entity: &EntityMetadata,
        backend: BackendKind,
        pk: &Ident,
        rename_fields: Option<&str>,
        serde_rename_all: Option<&str>,
    ) -> syn::Result<Self> {
        let mut child_columns = Vec::new();
        // The operations derive only passes fields from syn::Fields::Named.
        let parsed = fields
            .iter()
            .map(|field| Ok((field, parse_field_metadata(field)?)))
            .collect::<syn::Result<Vec<_>>>()?;

        let find_field = |name: &str, source: &Field| {
            parsed
                .iter()
                .find(|(field, _)| field.ident.as_ref().is_some_and(|id| id == name))
                .ok_or_else(|| {
                    syn::Error::new_spanned(source, format!("unknown nested_create field `{name}`"))
                })
        };
        let validate_binding = |field: &Field, meta: &FieldMetadata, allow_pk: bool| {
            let id = field.ident.as_ref().expect("named field");
            if meta.is_relation
                || meta.skip_db
                || !meta.write
                || meta.managed_version
                || meta.timestamp_behavior(&id.to_string()).exclude_input
                || is_option_type(&field.ty)
                || (!allow_pk
                    && (meta.is_primary_key || id == pk || (meta.skip_input && !meta.input_only)))
                || classify_relation_value_type(&field.ty).is_none()
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "nested_create bindings require non-nullable, writable relation key fields without managed values or write transforms; a child binding must be a public create field other than its primary key",
                ));
            }
            Ok(())
        };
        let key_fields = if let Some((names, span)) = &entity.nested_create_keys {
            names
                .iter()
                .map(|name| {
                    let (field, meta) = parsed
                        .iter()
                        .find(|(field, _)| field.ident.as_ref().is_some_and(|id| id == name))
                        .ok_or_else(|| {
                            syn::Error::new(
                                *span,
                                format!("unknown nested_create_keys field `{name}`"),
                            )
                        })?;
                    validate_binding(field, meta, false)?;
                    child_columns.push(relation_column_identity(
                        backend,
                        meta.db_column.as_deref().unwrap_or(name),
                        false,
                    ));
                    Ok((field.ident.clone().expect("named field"), field.ty.clone()))
                })
                .collect::<syn::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        let binding_index = |fields: &[Ident],
                             column: Option<&str>|
         -> syn::Result<Option<usize>> {
            let Some(column) = column else {
                return Ok(None);
            };
            let index = fields.iter().position(|id| {
                parsed.iter().any(|(field, meta)| {
                    field.ident.as_ref() == Some(id)
                        && meta
                            .db_column
                            .as_deref()
                            .map_or_else(|| id == column, |db| db == column)
                })
            });
            index.map(Some).ok_or_else(|| syn::Error::new(pk.span(),
                format!("nested_create bindings must include the declared INSERT RLS scope column `{column}`")))
        };
        let rls = entity.rls.as_ref().and_then(|rls| rls.insert.as_ref());
        let tenant = rls.and_then(|rls| rls.tenant_column.as_deref());
        let owner = rls.and_then(|rls| rls.owner_column.as_deref());
        let mut relations = Vec::new();
        for (field, meta) in &parsed {
            if !meta.relation_nested_create {
                continue;
            }
            if !meta.relation_multiple
                || meta.relation_source_condition.is_some()
                || meta.relation_target_condition.is_some()
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "nested_create requires an unconditional collection relation",
                ));
            }
            let target = meta
                .relation_target
                .as_deref()
                .and_then(|name| syn::parse_str::<Ident>(name).ok())
                .ok_or_else(|| {
                    syn::Error::new_spanned(
                        field,
                        "nested_create requires a target entity identifier",
                    )
                })?;
            let source_names = meta
                .relation_from_fields
                .clone()
                .unwrap_or_else(|| vec![pk.to_string()]);
            let to = meta.relation_to_fields.clone().ok_or_else(|| {
                syn::Error::new_spanned(field, "nested_create requires explicit `to` fields")
            })?;
            if source_names.len() != to.len()
                || !source_names.iter().any(|name| pk == name)
                || has_duplicate(&source_names)
                || has_duplicate(&to)
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "nested_create requires distinct, paired from/to fields including the parent's primary key",
                ));
            }
            let to = to
                .iter()
                .map(|name| relation_column_identity(backend, name, true))
                .collect();
            let from = source_names
                .iter()
                .map(|name| {
                    let (source, meta) = find_field(name, field)?;
                    validate_binding(source, meta, true)?;
                    Ok(source.ident.clone().expect("named field"))
                })
                .collect::<syn::Result<Vec<_>>>()?;
            let field = field.ident.clone().expect("named field");
            let graphql_name =
                graphql_field_name(meta, &field.to_string(), rename_fields, serde_rename_all);
            relations.push(Relation {
                tenant_index: binding_index(&from, tenant)?,
                owner_index: binding_index(&from, owner)?,
                field,
                graphql_name,
                target,
                from,
                to,
            });
        }
        let (child_tenant, child_owner) = if key_fields.is_empty() {
            (None, None)
        } else {
            let keys = key_fields
                .iter()
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            (binding_index(&keys, tenant)?, binding_index(&keys, owner)?)
        };
        if (!key_fields.is_empty() || !relations.is_empty())
            && (entity.schema_only || entity.append_only || entity.dependent_deletes)
        {
            return Err(syn::Error::new(
                pk.span(),
                "nested_create requires ordinary writable entities and is incompatible with schema_only, append_only and dependent_deletes",
            ));
        }
        if !relations.is_empty()
            && (entity.upsert.is_some() || entity.ai_mutations.contains_key("create"))
        {
            return Err(syn::Error::new(
                pk.span(),
                "nested_create is incompatible with upsert or an AI create policy on the parent",
            ));
        }
        Ok(Self {
            keys: key_fields,
            relations,
            child_columns,
            child_tenant,
            child_owner,
        })
    }

    pub(super) fn has_relations(&self) -> bool {
        !self.relations.is_empty()
    }

    pub(super) fn validate_input_names(
        &self,
        names: &mut std::collections::HashSet<String>,
    ) -> syn::Result<()> {
        for relation in &self.relations {
            if !names.insert(relation.graphql_name.clone()) {
                return Err(syn::Error::new(
                    relation.field.span(),
                    format!(
                        "duplicate nested_create input field `{}`",
                        relation.graphql_name
                    ),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn argument_description(&self) -> String {
        let lists = self
            .relations
            .iter()
            .map(|relation| {
                format!(
                    "{} [{}!]",
                    relation.graphql_name,
                    child_input(&relation.target)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Parent values and optional child lists ({lists}). The server supplies relation keys. At most 50 child rows total."
        )
    }

    pub(super) fn parent(&self, pk: &Ident) -> Parent {
        let mut parent = Parent::default();
        for (index, relation) in self.relations.iter().enumerate() {
            let Relation {
                field,
                target,
                from,
                to,
                graphql_name,
                tenant_index,
                owner_index,
            } = relation;
            let child_input = child_input(target);
            let nested = format_ident!("__gom_children_{index}");
            let prepared = format_ident!("__gom_prepared_{index}");
            let from_values = from.iter().map(|field| {
                if field == pk {
                    quote! { ::std::clone::Clone::clone(created_pk) }
                } else {
                    quote! { ::std::clone::Clone::clone(&input.#field) }
                }
            });
            let matches = from.iter().enumerate().map(|(idx, field)| {
                let idx = syn::Index::from(idx);
                quote! { entity.#field != __gom_binding.#idx }
            });
            let tenant = position(*tenant_index);
            let owner = position(*owner_index);

            parent.fields.extend(quote! {
                #[doc = "Create related rows in list order in the same transaction. The server supplies the relation keys. At most 50 child rows may be supplied across all lists."]
                #[graphql(name = #graphql_name)]
                #field: ::std::option::Option<::std::vec::Vec<#child_input>>,
            });
            parent.assertions.extend(quote! {
                const _: () = #target::__gom_assert_nested_create_binding(&[#(#to),*], #tenant, #owner);
            });
            parent.extracted_types.push(quote! { #child_input });
            parent.prepared_targets.push(target.clone());
            parent.children_idents.push(nested.clone());
            parent.prepared_idents.push(prepared.clone());
            parent.extract.extend(quote! {
                let #nested = __gom_input.#field.take().unwrap_or_default();
                __gom_child_count = __gom_child_count.saturating_add(#nested.len());
            });
            parent.prepare.extend(quote! {
                let #prepared = __gom_prepare
                    .prepare_children::<#target>(
                        ctx,
                        #graphql_name,
                        #nested,
                        (#(#from_values,)*),
                    )
                    .await?;
            });
            parent.write.extend(quote! {
                #prepared
                    .write(ctx, __gom_tx, |__gom_binding| !(false #(|| #matches)*))
                    .await?;
            });
        }
        parent
    }
}

fn has_duplicate(names: &[String]) -> bool {
    names
        .iter()
        .enumerate()
        .any(|(index, name)| names[..index].contains(name))
}

pub(super) fn position(value: Option<usize>) -> TokenStream {
    match value {
        Some(index) => quote! { ::std::option::Option::Some(#index) },
        None => quote! { ::std::option::Option::<usize>::None },
    }
}

pub(super) fn child_input(entity: &Ident) -> Ident {
    format_ident!("NestedCreate{}Input", entity)
}

#[derive(Default)]
pub(super) struct Parent {
    fields: TokenStream,
    assertions: TokenStream,
    extracted_types: Vec<TokenStream>,
    prepared_targets: Vec<Ident>,
    children_idents: Vec<Ident>,
    prepared_idents: Vec<Ident>,
    extract: TokenStream,
    prepare: TokenStream,
    write: TokenStream,
}

impl Parent {
    pub(super) fn assertions(&self) -> &TokenStream {
        &self.assertions
    }

    pub(super) fn fields(&self) -> &TokenStream {
        &self.fields
    }

    pub(super) fn extracted_type(&self) -> TokenStream {
        let extracted = &self.extracted_types;
        quote! { (#(::std::vec::Vec<#extracted>,)*) }
    }

    pub(super) fn prepared_type(&self, backend_marker: &TokenStream) -> TokenStream {
        let targets = &self.prepared_targets;
        quote! {
            (#(::graphql_orm::__private::write_pipeline::PreparedNestedCreateGroup<#targets, #backend_marker>,)*)
        }
    }

    pub(super) fn hygiene_guards(&self) -> TokenStream {
        let children_idents = &self.children_idents;
        let prepared_idents = &self.prepared_idents;
        quote! {
            #[allow(unused_imports)]
            use ::std::convert::{
                identity as __gom_input,
                identity as __gom_child_count,
                identity as __gom_prepare,
                identity as __gom_children,
                identity as __gom_prepared,
                identity as __gom_binding,
                identity as __gom_nested,
                #(identity as #children_idents,)*
                #(identity as #prepared_idents,)*
            };
        }
    }

    pub(super) fn extract_body(&self) -> TokenStream {
        let extract = &self.extract;
        let children_idents = &self.children_idents;
        quote! {
            let mut __gom_input = input;
            let mut __gom_child_count = 0usize;
            #extract
            (__gom_input.into(), (#(#children_idents,)*), __gom_child_count)
        }
    }

    pub(super) fn prepare_body(&self) -> TokenStream {
        let prepare = &self.prepare;
        let children_idents = &self.children_idents;
        let prepared_idents = &self.prepared_idents;
        quote! {
            let (#(#children_idents,)*) = __gom_children;
            #prepare
            ::std::result::Result::Ok((#(#prepared_idents,)*))
        }
    }

    pub(super) fn write_body(&self) -> TokenStream {
        let write = &self.write;
        let prepared_idents = &self.prepared_idents;
        quote! {
            let (#(#prepared_idents,)*) = __gom_prepared;
            #write
            ::std::result::Result::Ok(())
        }
    }
}

pub(in crate::operations) struct Child<'a> {
    pub(in crate::operations) keys: &'a [(syn::Ident, syn::Type)],
    pub(in crate::operations) columns: &'a [String],
    pub(in crate::operations) context_bindings: &'a [TokenStream],
    pub(in crate::operations) supplied_pk: Option<&'a syn::Ident>,
    pub(in crate::operations) fields: &'a [TokenStream],
    pub(in crate::operations) conversion: &'a [TokenStream],
    pub(in crate::operations) tenant: Option<usize>,
    pub(in crate::operations) owner: Option<usize>,
}

pub(in crate::operations) struct ChildPipeline<'a> {
    pub(in crate::operations) struct_name: &'a Ident,
    pub(in crate::operations) field_case_rule: &'a str,
    pub(in crate::operations) backend_marker: &'a TokenStream,
    pub(in crate::operations) create_mutation_name: &'a str,
    pub(in crate::operations) input_arg_name: &'a str,
    pub(in crate::operations) create_input: &'a Ident,
    pub(in crate::operations) create_client_supplied: &'a TokenStream,
    pub(in crate::operations) create_hook_input_key_id: &'a TokenStream,
    pub(in crate::operations) create_hook_row_key_id: &'a TokenStream,
}

impl Child<'_> {
    pub(in crate::operations) fn generate(self, pipeline: ChildPipeline<'_>) -> TokenStream {
        let ChildPipeline {
            struct_name,
            field_case_rule,
            backend_marker,
            create_mutation_name,
            input_arg_name,
            create_input,
            create_client_supplied,
            create_hook_input_key_id,
            create_hook_row_key_id,
        } = pipeline;
        let Child {
            keys,
            columns,
            context_bindings,
            supplied_pk,
            fields,
            conversion,
            tenant,
            owner,
        } = self;
        let nested_input = child_input(struct_name);
        let graphql_name = nested_input.to_string();
        let types = keys.iter().map(|(_, ty)| ty);
        let binding_type = quote! { (#(#types,)*) };
        let supplied_key = supplied_pk.map_or_else(
            || quote! { ::std::option::Option::None },
            |field| {
                quote! {
                    ::std::option::Option::Some(
                        <Self as ::graphql_orm::__private::repository_write::GeneratedSingleKeyRepository>::__gom_id_string(&input.#field)
                    )
                }
            },
        );
        let tenant = position(tenant);
        let owner = position(owner);
        let matches_binding = |row: TokenStream| {
            let matches = keys.iter().enumerate().map(|(index, (field, _))| {
                let index = syn::Index::from(index);
                quote! { #row.#field != binding.#index }
            });
            quote! { !(false #(|| #matches)*) }
        };
        let input_matches = matches_binding(quote! { input });
        let row_matches = matches_binding(quote! { entity });

        let nested_input_def = crate::input_object::input_object(quote! {
            #[doc(hidden)]
            #[derive(Clone, Debug)]
            #[graphql(name = #graphql_name, rename_fields = #field_case_rule)]
            pub struct #nested_input {
                #(#fields)*
            }
        });
        quote! {
            #nested_input_def

            impl #struct_name {
                #[doc(hidden)]
                pub const fn __gom_assert_nested_create_binding(
                    fields: &[&str],
                    parent_tenant: ::std::option::Option<usize>,
                    parent_owner: ::std::option::Option<usize>,
                ) {
                    let expected: &[&str] = &[#(#columns),*];
                    assert!(fields.len() == expected.len(),
                        "nested_create relation to fields must match the child's nested_create_keys");
                    let mut field = 0;
                    while field < fields.len() {
                        let actual = fields[field].as_bytes();
                        let expected = expected[field].as_bytes();
                        assert!(actual.len() == expected.len(),
                            "nested_create relation to fields must match the child's nested_create_keys");
                        let mut byte = 0;
                        while byte < actual.len() {
                            assert!(actual[byte] == expected[byte],
                                "nested_create relation to fields must match the child's nested_create_keys");
                            byte += 1;
                        }
                        field += 1;
                    }
                    if let (::std::option::Option::Some(parent), ::std::option::Option::Some(child)) =
                        (parent_tenant, #tenant)
                    {
                        assert!(parent == child, "nested_create must map the parent INSERT RLS tenant column to the child's");
                    }
                    if let (::std::option::Option::Some(parent), ::std::option::Option::Some(child)) =
                        (parent_owner, #owner)
                    {
                        assert!(parent == child, "nested_create must map the parent INSERT RLS owner column to the child's");
                    }
                }
            }

            const _: () = {
                impl ::graphql_orm::__private::write_pipeline::GeneratedNestedCreateChild<#backend_marker> for #struct_name {
                    type NestedInput = #nested_input;
                    type Binding = #binding_type;

                    const __GOM_CREATE_MUTATION_NAME: &'static str = #create_mutation_name;
                    const __GOM_INPUT_ARG_NAME: &'static str = #input_arg_name;

                    fn __gom_nested_context_bindings(
                        values: &mut ::graphql_orm::async_graphql::indexmap::IndexMap<
                            ::graphql_orm::async_graphql::Name,
                            ::graphql_orm::async_graphql::Value,
                        >,
                        binding: &Self::Binding,
                    ) {
                        #(#context_bindings)*
                    }

                    fn __gom_nested_into_create_input(
                        input: Self::NestedInput,
                        binding: &Self::Binding,
                    ) -> Self::CreateInput {
                        #create_input { #(#conversion)* }
                    }

                    #[allow(unused_variables)]
                    fn __gom_nested_supplied_key(
                        input: &Self::CreateInput,
                    ) -> ::std::option::Option<::std::string::String> {
                        #supplied_key
                    }

                    #[allow(unused_variables)]
                    fn __gom_nested_client_supplied(
                        input: &Self::CreateInput,
                    ) -> ::std::collections::HashSet<&'static str> {
                        #create_client_supplied
                        __gom_client_supplied
                    }

                    fn __gom_nested_input_matches_binding(
                        input: &Self::CreateInput,
                        binding: &Self::Binding,
                    ) -> bool {
                        #input_matches
                    }

                    fn __gom_nested_row_matches_binding(
                        entity: &Self,
                        binding: &Self::Binding,
                    ) -> bool {
                        #row_matches
                    }

                    fn __gom_nested_create_input_key_id(
                        created_pk: &Self::Id,
                    ) -> (::std::string::String, impl ::std::marker::Send) {
                        #create_hook_input_key_id
                    }

                    fn __gom_nested_created_row_key_id(
                        entity: &Self,
                    ) -> (::std::string::String, impl ::std::marker::Send) {
                        #create_hook_row_key_id
                    }
                }
            };
        }
    }
}
