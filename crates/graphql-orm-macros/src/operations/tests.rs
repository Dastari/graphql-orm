use super::generate_graphql_operations;
use super::sql_binds::{
    contains_question_mark, ensure_pure_update_assignments, first_identifier_in,
};
use super::upsert::nested_create_participation;
use crate::backend::{BackendKind, resolve_backend};
use quote::quote;

mod nested_create_participation_tests {
    use super::nested_create_participation;

    fn participates(tokens: proc_macro2::TokenStream) -> bool {
        nested_create_participation(&syn::parse2(tokens).expect("derive input")).is_some()
    }

    #[test]
    fn finds_both_declarations_of_a_nested_create() {
        // The child's own declaration.
        assert!(participates(quote::quote! {
            #[graphql_entity(table = "lines", nested_create_keys = ["order_id"])]
            struct Line { id: String, order_id: String }
        }));
        // A parent relation that creates children.
        assert!(participates(quote::quote! {
            #[graphql_entity(table = "orders")]
            struct Order {
                id: String,
                #[relation(target = "Line", from = "id", to = "order_id", multiple, nested_create)]
                lines: Vec<Line>,
            }
        }));
        // Neither: other options and other attributes that share a word.
        assert!(!participates(quote::quote! {
            #[graphql_entity(table = "orders", upsert = "nested_create_keys")]
            #[doc = "nested_create"]
            struct Order {
                id: String,
                #[relation(target = "Line", from = "id", to = "order_id", multiple)]
                lines: Vec<Line>,
                #[graphql_orm(private)]
                nested_create: String,
            }
        }));
    }
}

mod composite_keyset_tests {
    use super::generate_graphql_operations;

    fn entity(order: &str) -> syn::DeriveInput {
        let order = syn::LitStr::new(order, proc_macro2::Span::call_site());
        syn::parse_quote! {
            #[graphql_entity(table = "composite_keyset_fixture", keyset = #order)]
            struct CompositeKeysetFixture {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                partition_key: String,
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                item_no: i64,
                rank: i64,
            }
        }
    }

    #[test]
    fn complete_tuple_is_required_as_the_unique_order_suffix() {
        assert!(
            generate_graphql_operations(&entity("rank desc, partition_key asc, item_no asc"))
                .is_ok()
        );
        for order in [
            "rank desc, partition_key asc",
            "rank desc, item_no asc",
            "rank desc, item_no asc, partition_key asc",
        ] {
            let error = generate_graphql_operations(&entity(order)).unwrap_err();
            assert!(
                error.to_string().contains("every primary-key field"),
                "{error}"
            );
        }
    }

    #[test]
    fn incomplete_or_trailing_keyset_order_tokens_are_rejected() {
        for order in [
            "rank desc nulls, partition_key asc, item_no asc",
            "rank desc nulls last ascending, partition_key asc, item_no asc",
        ] {
            let Err(error) = generate_graphql_operations(&entity(order)) else {
                panic!("malformed keyset order should be rejected: {order}");
            };
            assert!(
                error.to_string().contains("keyset entries must use"),
                "{error}"
            );
        }
    }

    #[test]
    fn duplicate_composite_order_fields_are_rejected() {
        let error = generate_graphql_operations(&entity(
            "partition_key asc, rank desc, partition_key asc, item_no asc",
        ))
        .unwrap_err();
        assert!(
            error.to_string().contains("must not repeat a field"),
            "{error}"
        );
    }
}

mod query_shape_tests {
    use super::generate_graphql_operations;

    fn entity(shapes: &str) -> syn::DeriveInput {
        let shapes = syn::LitStr::new(shapes, proc_macro2::Span::call_site());
        syn::parse_quote! {
            #[graphql_entity(table = "query_shape_fixture", query_shapes = #shapes)]
            struct QueryShapeFixture {
                #[primary_key]
                id: String,
            }
        }
    }

    #[test]
    fn malformed_or_unavailable_query_selections_fail_closed() {
        assert!(generate_graphql_operations(&entity("list")).is_ok());
        for shapes in [
            "",
            "unknown",
            "single,single",
            "keyset",
            "scan",
            "search",
            "aggregate",
        ] {
            assert!(
                generate_graphql_operations(&entity(shapes)).is_err(),
                "{shapes}"
            );
        }
    }
}

/// Extra `graphql_entity` arguments that let a test fixture generate write
/// operations on whichever backend feature the test run enables.
///
/// SQL Server entities are read-only unless their schema policy is
/// `external_writable`; the other backends are always writable. Fixtures name
/// no backend, so the enabled one is used.
fn writable_fixture_arguments() -> proc_macro2::TokenStream {
    if cfg!(feature = "mssql") {
        quote! { , schema_policy = "external_writable" }
    } else {
        quote! {}
    }
}

#[cfg(feature = "sqlite")]
mod upsert_primary_key_tests {
    use super::generate_graphql_operations;

    #[test]
    fn the_whole_composite_primary_key_is_an_upsert_target() {
        let input: syn::DeriveInput = syn::parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "allocations", upsert = "region, slot")]
            struct Allocation {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                region: String,
                #[primary_key]
                #[graphql_orm(auto_generated = false, db_column = "slot_number")]
                slot: i64,
                label: String,
            }
        };
        if let Err(error) = generate_graphql_operations(&input) {
            panic!("{error}");
        }
        let partial: syn::DeriveInput = syn::parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "allocations", upsert = "slot")]
            struct Allocation {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                region: String,
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                slot: i64,
            }
        };
        let error = generate_graphql_operations(&partial).unwrap_err();
        assert!(
            error.to_string().contains("must match a unique field"),
            "{error}"
        );
    }

    #[test]
    fn an_implicit_renamed_id_key_is_an_upsert_target() {
        let input: syn::DeriveInput = syn::parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "records", upsert = "id")]
            struct Record {
                #[graphql_orm(auto_generated = false, db_column = "record_key")]
                id: String,
                label: String,
            }
        };
        if let Err(error) = generate_graphql_operations(&input) {
            panic!("{error}");
        }
    }
}

mod update_assignment_tests {
    use super::{
        contains_question_mark, ensure_pure_update_assignments, first_identifier_in,
        generate_graphql_operations,
    };
    use quote::quote;

    fn generated(entity: syn::DeriveInput) -> String {
        generate_graphql_operations(&entity)
            .expect("operations generate")
            .to_string()
    }

    fn count(haystack: &str, needle: &str) -> usize {
        haystack.matches(needle).count()
    }

    /// The per-field UPDATE assignments are emitted once per entity and called
    /// from every generated update path (#677).
    #[test]
    fn infallible_assignments_are_emitted_once_and_shared_with_graphql() {
        let writable = super::writable_fixture_arguments();
        let generated = generated(syn::parse_quote! {
            #[graphql_entity(table = "update_assignment_fixture" #writable)]
            struct UpdateAssignmentFixture {
                #[primary_key]
                id: String,
                title: String,
                rank: Option<i64>,
            }
        });
        assert_eq!(
            count(&generated, "changed_fields . push (\"title\")"),
            1,
            "the title assignment is emitted once"
        );
        assert_eq!(count(&generated, "changed_fields . push (\"rank\")"), 1);
        assert_eq!(count(&generated, "fn __gom_push_update_assignments ("), 1);
        assert_eq!(
            count(&generated, "fn __gom_push_update_assignments_graphql ("),
            0,
            "an infallible list needs no GraphQL-typed copy"
        );
        // Shared by all repository and GraphQL update paths through
        // GeneratedSingleKeyRepository (GeneratedUpdate inherits the default
        // adapter that maps sqlx errors with graphql_error_from_sqlx).
        assert_eq!(
            count(
                &generated,
                ":: __gom_push_update_assignments (& input , & mut set_clauses , & mut changed_fields , & mut values ,) ?"
            ),
            1
        );
        assert_eq!(
            count(&generated, "fn __gom_build_graphql_update_assignments ("),
            0,
            "an infallible list inherits GeneratedUpdate's default assignment builder"
        );
    }

    /// A fallible conversion names its error type, so the GraphQL update
    /// adapter uses a helper that fails with `async_graphql::Error`.
    #[test]
    fn fallible_assignments_keep_a_graphql_typed_copy() {
        let writable = super::writable_fixture_arguments();
        let generated = generated(syn::parse_quote! {
            #[graphql_entity(table = "update_assignment_json_fixture" #writable)]
            struct UpdateAssignmentJsonFixture {
                #[primary_key]
                id: String,
                tags: Vec<String>,
            }
        });
        assert_eq!(count(&generated, "changed_fields . push (\"tags\")"), 2);
        assert_eq!(count(&generated, "fn __gom_push_update_assignments ("), 1);
        assert_eq!(
            count(&generated, "fn __gom_push_update_assignments_graphql ("),
            1
        );
        assert_eq!(
            count(
                &generated,
                ":: __gom_push_update_assignments_graphql (& input , & mut set_clauses , & mut changed_fields , & mut values ,) ?"
            ),
            1
        );
        assert_eq!(
            count(
                &generated,
                ":: __gom_push_update_assignments (& input , & mut set_clauses , & mut changed_fields , & mut values ,) ?"
            ),
            1
        );
    }

    /// Field write checks run before the shared assignment helper (#677, #678).
    #[test]
    fn field_write_checks_precede_the_assignment_helper() {
        let writable = super::writable_fixture_arguments();
        let generated = generated(syn::parse_quote! {
            #[graphql_entity(table = "update_assignment_policy_fixture" #writable)]
            struct UpdateAssignmentPolicyFixture {
                #[primary_key]
                id: String,
                #[graphql_orm(write_policy = "fixture.title.write")]
                title: String,
            }
        });
        let body_of = |signature: &str| -> &str {
            let start = generated
                .find(signature)
                .unwrap_or_else(|| panic!("generated code has `{signature}`"));
            let rest = &generated[start..];
            let end = rest[signature.len()..]
                .find("async fn ")
                .map_or(rest.len(), |next| next + signature.len());
            &rest[..end]
        };
        let helper_call = ":: __gom_push_update_assignments (";

        let resolver = body_of("async fn update (");
        assert!(resolver.contains("__run_generated_update ::"));
        assert!(
            generated.contains("__GOM_UPDATE_FIELDS")
                && generated.contains("\"fixture.title.write\""),
            "generated update field descriptors carry the field write policy"
        );
        assert!(
            !generated.contains("async fn __gom_prepare_update"),
            "field write checks and assignments run in the runtime update pipeline"
        );
        assert!(
            !generated.contains("async fn __gom_authorize_repository_update_field_writes"),
            "dead repository field-write helper is no longer emitted"
        );
        assert_eq!(count(&generated, helper_call), 1);

        let repository = body_of("pub async fn update_by_id (");
        assert!(
            repository.contains("__update_by_id ::"),
            "update_by_id delegates to the hoisted repository write state machine"
        );
    }

    #[test]
    fn impure_assignment_lists_are_refused() {
        let span = proc_macro2::Span::call_site();
        let pure = [quote! {
            if let Some(ref val) = input.title {
                changed_fields.push("title");
                set_clauses.push(format!("{} = ?", "title"));
                values.push(convert(val)?);
            }
        }];
        assert!(ensure_pure_update_assignments("update_field_checks_repo", &pure, span).is_ok());

        for (tokens, found) in [
            (
                quote! { if !db.check_field_write(input).await? { input.title = None; } },
                "db",
            ),
            (quote! { let allowed = { policy(ctx) }; }, "ctx"),
            (quote! { let allowed = check(input).await; }, "await"),
            (
                quote! { if input.title.is_none() { return Ok(()); } },
                "return",
            ),
        ] {
            let error =
                ensure_pure_update_assignments("update_field_checks_graphql", &[tokens], span)
                    .expect_err("an impure entry is refused")
                    .to_string();
            assert!(error.contains(&format!("`update_field_checks_graphql` contains `{found}`")));
            assert!(error.contains("update_policy_checks"));
            assert!(error.contains("update_runtime_policy_checks"));
            assert!(error.contains("authorize_repository_update_fields"));
        }
    }

    #[test]
    fn identifier_detection_ignores_literals_and_longer_names() {
        assert_eq!(
            first_identifier_in(
                quote! { values.push(db_column("ctx return await", context)); },
                &["await", "return", "ctx", "db"],
                &["await"]
            ),
            None
        );
        assert_eq!(
            first_identifier_in(quote! { values.push({ [db] }); }, &["ctx", "db"], &[]),
            Some("db")
        );
    }

    /// `input.db` and `input.ctx` read fields the entity declares; a
    /// free-standing `db` or `ctx`, and `.await`, are still reported.
    #[test]
    fn identifier_detection_ignores_member_names_but_not_await() {
        let names = ["await", "return", "ctx", "db"];
        assert_eq!(
            first_identifier_in(
                quote! {
                    if let Some(ref val) = input.db { values.push(convert(val.ctx())); }
                    if let Some(ref val) = input.r#return { values.push(convert(val)); }
                    if let Some(ref val) = input.r#await { values.push(r#return(val)); }
                },
                &names,
                &["await"]
            ),
            None
        );
        assert_eq!(
            first_identifier_in(quote! { input.db.push(db.pool()); }, &names, &["await"]),
            Some("db")
        );
        assert_eq!(
            first_identifier_in(quote! { check(input.ctx, ctx); }, &names, &["await"]),
            Some("ctx")
        );
        assert_eq!(
            first_identifier_in(quote! { check(input.db).await; }, &names, &["await"]),
            Some("await")
        );
        assert_eq!(
            first_identifier_in(quote! { value.return_code(); return; }, &names, &["await"]),
            Some("return")
        );
    }

    /// An entity may name its own fields `db` and `ctx` (#680).
    #[test]
    fn fields_named_db_and_ctx_generate() {
        let writable = super::writable_fixture_arguments();
        let generated = generated(syn::parse_quote! {
            #[graphql_entity(table = "update_assignment_names_fixture" #writable)]
            struct UpdateAssignmentNamesFixture {
                #[primary_key]
                id: String,
                db: String,
                ctx: Option<String>,
            }
        });
        assert_eq!(count(&generated, "changed_fields . push (\"db\")"), 1);
        assert_eq!(count(&generated, "changed_fields . push (\"ctx\")"), 1);
        assert_eq!(count(&generated, "= input . db"), 1);
        assert_eq!(count(&generated, "= input . ctx"), 1);
    }

    /// Raw identifiers are not the keywords the purity check looks for.
    #[test]
    fn raw_identifier_fields_generate() {
        let writable = super::writable_fixture_arguments();
        let generated = generated(syn::parse_quote! {
            #[graphql_entity(table = "update_assignment_raw_fixture" #writable)]
            struct UpdateAssignmentRawFixture {
                #[primary_key]
                id: String,
                r#return: String,
                r#await: Option<String>,
            }
        });
        assert_eq!(count(&generated, "= input . r#return"), 1);
        assert_eq!(count(&generated, "= input . r#await"), 1);
    }

    #[test]
    fn question_mark_detection_ignores_literals_and_reads_groups() {
        assert!(!contains_question_mark(
            quote! { set_clauses.push(format!("{} = ?", "title")); }
        ));
        assert!(contains_question_mark(
            quote! { values.push({ convert(value)? }); }
        ));
    }
}

mod write_transform_rejection_tests {
    #[test]
    fn rejects_write_transforms_instead_of_skipping_typed_binds() {
        let writable = super::writable_fixture_arguments();
        let input = syn::parse_quote! {
            #[graphql_entity(table = "transform_records" #writable)]
            struct TransformRecord {
                #[primary_key]
                id: String,
                #[transform(write = "protect")]
                value: i64,
            }
        };
        let error = super::generate_graphql_operations(&input)
            .expect_err("write transforms must not be silently bypassed");
        assert!(error.to_string().contains("transform(write"));
    }
}

#[test]
fn generated_updates_quote_the_implicit_timestamp_column() {
    use quote::ToTokens;

    let policy = writable_fixture_arguments();
    let input = syn::parse_quote! {
        #[graphql_entity(table = "timestamp_records" #policy)]
        struct TimestampRecord {
            #[primary_key]
            id: String,
            title: String,
            #[graphql_orm(db_column = "updated_at")]
            modified: i64,
        }
    };
    let backend = resolve_backend(None, proc_macro2::Span::call_site(), "test").unwrap();
    let epoch = crate::backend::backend_current_epoch_expr(backend);
    let expected = if backend == BackendKind::Mssql {
        format!("[updated_at] = {epoch}")
    } else {
        format!(r#""updated_at" = {epoch}"#)
    };
    let quoted = syn::LitStr::new(&expected, proc_macro2::Span::call_site())
        .to_token_stream()
        .to_string();
    let generated = generate_graphql_operations(&input).unwrap().to_string();
    assert!(
        generated.contains(&quoted),
        "missing static quoted timestamp assignment `{quoted}`"
    );
    assert!(!generated.contains(r#""updated_at = {}""#));
    assert!(!generated.contains(r#""\"updated_at\" = {}""#));
    assert!(!generated.contains(r#""[updated_at] = {}""#));
}

mod changed_resolver_tests {
    use super::generate_graphql_operations;

    #[test]
    fn generated_changed_resolver_delegates_stream_and_authority_checks() {
        for options in [
            quote::quote! {},
            quote::quote! { , append_only = true },
            quote::quote! { , schema_policy = "external_read_only" },
        ] {
            let entity = syn::parse_quote! {
                #[graphql_entity(table = "changed_fixture" #options)]
                struct ChangedFixture {
                    #[primary_key]
                    #[graphql_orm(auto_generated = false)]
                    id: String,
                }
            };
            let generated: syn::File =
                syn::parse2(generate_graphql_operations(&entity).unwrap()).unwrap();
            let resolver = generated.items.iter().find_map(|item| {
                let syn::Item::Impl(implementation) = item else {
                    return None;
                };
                if !matches!(
                    implementation.self_ty.as_ref(),
                    syn::Type::Path(path) if path.path.is_ident("ChangedFixtureSubscriptions")
                ) {
                    return None;
                }
                implementation.items.iter().find_map(|item| match item {
                    syn::ImplItem::Fn(method) if method.sig.ident == "on_changed" => Some(method),
                    _ => None,
                })
            });
            let body = &resolver.expect("generated Changed resolver").block;
            let statements: Vec<_> = body
                .stmts
                .iter()
                .filter(|statement| !matches!(statement, syn::Stmt::Item(_)))
                .collect();
            assert!(
                matches!(statements.as_slice(), [syn::Stmt::Expr(syn::Expr::Await(awaited), None)]
                    if matches!(awaited.base.as_ref(), syn::Expr::Call(call)
                        if matches!(call.func.as_ref(), syn::Expr::Path(path)
                            if path.path.segments.last().unwrap().ident == "open_generated_changed"))),
                "Changed must delegate to the shared stream runtime"
            );
        }
    }
}

#[cfg(feature = "sqlite")]
mod hoisted_write_modes_tests {
    use super::generate_graphql_operations;

    fn body_of<'a>(generated: &'a str, signature: &str) -> &'a str {
        let start = generated
            .find(signature)
            .unwrap_or_else(|| panic!("generated code missing `{signature}`"));
        let rest = &generated[start..];
        let end = rest[signature.len()..]
            .find("async fn ")
            .map_or(rest.len(), |next| next + signature.len());
        &rest[..end]
    }

    #[test]
    fn upsert_cas_append_only_and_composite_writes_delegate_to_private_helpers() {
        let upsert_cas = generate_graphql_operations(&syn::parse_quote! {
            #[graphql_entity(
                backend = "sqlite",
                table = "upsert_cas_items",
                unique_composite = "tenant_id,code",
                upsert = "tenant_id,code"
            )]
            struct UpsertCasItem {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                id: String,
                tenant_id: String,
                code: String,
                title: String,
                #[graphql_orm(version = "managed", default = "0")]
                version: i64,
            }
        })
        .unwrap()
        .to_string();
        assert!(body_of(&upsert_cas, "pub async fn upsert (").contains("__upsert ::"));
        assert!(body_of(&upsert_cas, "async fn upsert (").contains("__run_generated_upsert ::"));
        assert!(!body_of(&upsert_cas, "async fn upsert (").contains("__run_generated_write_hook"));
        assert!(body_of(&upsert_cas, "pub async fn upsert_many <").contains("__upsert_many ::"));
        assert!(!upsert_cas.contains("__gom_upsert_with_mutation_context"));
        assert!(upsert_cas.contains("__upsert_in_mutation_context ::"));
        assert!(upsert_cas.contains("__upsert_lookup ::"));
        assert!(!upsert_cas.contains("__gom_fetch_by_upsert_key_on"));
        assert!(!upsert_cas.contains("__gom_fetch_by_upsert_on"));
        assert!(
            body_of(&upsert_cas, "pub async fn compare_and_swap (")
                .contains("__compare_and_swap ::")
        );
        assert!(!upsert_cas.contains("__gom_compare_and_swap_with_mutation_context"));
        assert!(upsert_cas.contains("__compare_and_swap_in_context ::"));
        assert!(!upsert_cas.contains("__gom_insert_with_mutation_context"));
        assert!(!upsert_cas.contains("__gom_update_by_id_with_mutation_context"));
        assert!(!upsert_cas.contains("__gom_delete_by_id_with_mutation_context"));
        assert!(!upsert_cas.contains("__gom_update_where_with_mutation_context"));
        assert!(!upsert_cas.contains("__gom_delete_where_with_mutation_context"));
        assert!(!upsert_cas.contains("__gom_update_where_bounded_with_mutation_context"));
        assert!(!upsert_cas.contains("__gom_delete_where_bounded_with_mutation_context"));
        assert!(!upsert_cas.contains("__gom_fetch_by_id_on"));
        assert!(!upsert_cas.contains("__gom_fetch_created_by_id_on"));
        assert!(!upsert_cas.contains("__gom_fetch_by_id_locking"));
        assert!(!upsert_cas.contains("__gom_fetch_by_bound_id"));
        assert!(!upsert_cas.contains("__gom_emit_changed_event"));
        assert!(upsert_cas.contains("fn __gom_queue_changed_event ("));
        assert!(!upsert_cas.contains("async fn __gom_queue_changed_event"));
        assert!(upsert_cas.contains("GeneratedUpsertRepository for UpsertCasItem"));
        assert!(upsert_cas.contains("GeneratedCompareAndSwapRepository for UpsertCasItem"));

        let append_only = generate_graphql_operations(&syn::parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "append_events", append_only = true)]
            struct AppendEvent {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                id: String,
                payload: String,
            }
        })
        .unwrap()
        .to_string();
        assert!(
            body_of(&append_only, "pub async fn insert (")
                .contains("__run_mutation_context_insert ::")
        );
        assert!(!append_only.contains("__gom_insert_with_mutation_context"));
        assert!(append_only.contains("__append_only_insert_in_context ::"));
        assert!(!append_only.contains("__gom_fetch_by_id_locking"));
        assert!(!append_only.contains("__gom_fetch_created_by_id_on"));
        assert!(!append_only.contains("async fn __gom_fetch_by_id_on ("));
        assert!(append_only.contains("__append_only_fetch_created_by_key ::"));
        assert!(append_only.contains("fn __gom_queue_changed_event ("));
        assert!(!append_only.contains("async fn __gom_queue_changed_event"));
        assert!(append_only.contains("GeneratedAppendOnlyRepository for AppendEvent"));

        let composite = generate_graphql_operations(&syn::parse_quote! {
            #[graphql_entity(
                backend = "sqlite",
                table = "composite_rows",
                repository_mutations = true,
                upsert = "part_key,item_key"
            )]
            struct CompositeRow {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                part_key: String,
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                item_key: String,
                label: String,
            }
        })
        .unwrap()
        .to_string();
        assert!(!composite.contains("__gom_fetch_by_key_locking"));
        assert!(!composite.contains("__gom_fetch_by_key_on"));
        assert!(!composite.contains("__gom_fetch_created_by_key_on"));
        assert!(!composite.contains("__gom_insert_with_mutation_context"));
        assert!(composite.contains("__composite_insert_in_context ::"));
        assert!(!composite.contains("__gom_insert_if_absent_with_mutation_context"));
        assert!(composite.contains("__composite_insert_if_absent_in_context ::"));
        assert!(!composite.contains("__gom_update_by_key_with_mutation_context"));
        assert!(composite.contains("__composite_update_by_key_in_context ::"));
        assert!(!composite.contains("__gom_delete_by_key_with_mutation_context"));
        assert!(composite.contains("__composite_delete_by_key_in_context ::"));
        assert!(!composite.contains("__gom_update_where_bounded_with_mutation_context"));
        assert!(composite.contains("__composite_update_where_bounded_in_context ::"));
        assert!(!composite.contains("__gom_delete_where_bounded_with_mutation_context"));
        assert!(composite.contains("__composite_delete_where_bounded_in_context ::"));
        assert!(!composite.contains("__gom_update_if_with_mutation_context"));
        assert!(composite.contains("__composite_update_if_in_context ::"));
        assert!(composite.contains("__fetch_by_upsert ::"));
        assert!(
            body_of(&composite, "pub async fn update_by_key (")
                .contains("__run_mutation_context_update_by_key ::")
        );
        assert!(composite.contains("fn __gom_queue_changed_event ("));
        assert!(!composite.contains("async fn __gom_queue_changed_event"));
        assert!(composite.contains("GeneratedCompositeKeyRepository for CompositeRow"));
        assert!(composite.contains("GeneratedUpsertRepository for CompositeRow"));

        let searchable = generate_graphql_operations(&syn::parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "searchable_rows")]
            #[graphql_orm(search(index = true))]
            struct SearchableRow {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                id: String,
                #[graphql_orm(searchable(weight = "A"))]
                title: String,
            }
        })
        .unwrap()
        .to_string();
        assert!(
            body_of(&searchable, "pub async fn rebuild_search_index (")
                .contains("__rebuild_search_index ::")
        );
        assert!(
            body_of(&searchable, "pub async fn rebuild_search_document (")
                .contains("__rebuild_search_document ::")
        );
        assert!(
            body_of(&searchable, "async fn __gom_queue_changed_event (")
                .contains("__maintain_search_document_on ::")
        );
    }

    #[test]
    fn dependent_delete_and_update_delegate_to_write_pipeline_with_zero_hook_calls() {
        let parent = generate_graphql_operations(&syn::parse_quote! {
            #[graphql_entity(
                backend = "sqlite",
                table = "sealed_folders",
                plural = "SealedFolders",
                dependent_deletes,
                delete_expected_version = "required",
                notify_with = "Self::on_committed",
                transient_input(
                    type = "String",
                    on = "delete,update",
                    name = "reason",
                    required = true
                )
            )]
            #[graphql_orm(operation_authorization(
                categories = ["delete"],
                all_scope_templates = ["folders.{id}.delete"]
            ))]
            struct SealedFolder {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                id: String,
                name: String,
                #[graphql_orm(version = "managed", default = "0")]
                row_version: i64,
            }
        })
        .unwrap()
        .to_string();

        assert!(
            body_of(&parent, "async fn delete (")
                .contains("__run_generated_dependent_delete_with_transient ::")
        );
        assert!(
            body_of(&parent, "async fn update (")
                .contains("__run_generated_update_with_transient ::")
        );
        assert!(parent.contains("GeneratedDelete for SealedFolder"));
        assert!(parent.contains("GeneratedUpdate for SealedFolder"));
        assert!(parent.contains("GeneratedDependentWrite <"));
        assert!(parent.contains("__select_dependent_rows ::"));
        assert!(parent.contains("__prepare_dependent_write ::"));
        assert!(!parent.contains("async fn delete_many ("));
        assert!(!parent.contains("__run_generated_write_hook"));
        assert!(!parent.contains("__admit_generated_write_request"));
        assert!(!parent.contains("__gom_dependent_write_boundary"));
        assert!(!parent.contains("__gom_prepare_graphql_"));
        assert!(!parent.contains("__GomSealedFolderPrepared"));

        let child = generate_graphql_operations(&syn::parse_quote! {
            #[graphql_entity(
                backend = "sqlite",
                table = "sealed_items",
                plural = "SealedItems",
                dependent_deletes
            )]
            #[graphql_orm(operation_authorization(
                categories = ["update"],
                all_scope_templates = ["items.{id}.update"]
            ))]
            struct SealedItem {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                id: String,
                folder_id: Option<String>,
                #[graphql_orm(write_policy = "item.folder_id.write")]
                label: String,
                #[relation(
                    target = "SealedFolder",
                    from = "folder_id",
                    to = "id",
                    on_delete = "set_null"
                )]
                folder: Option<SealedFolder>,
            }
        })
        .unwrap()
        .to_string();

        assert!(
            body_of(&child, "async fn delete (").contains("__run_generated_dependent_delete ::")
        );
        assert!(body_of(&child, "async fn update (").contains("__run_generated_update ::"));
        assert!(child.contains("GeneratedDependentWrite <"));
        assert!(!child.contains("async fn delete_many ("));
        assert!(!child.contains("__run_generated_write_hook"));
        assert!(!child.contains("__admit_generated_write_request"));
        assert!(!child.contains("__gom_dependent_write_boundary"));
        assert!(!child.contains("__gom_prepare_graphql_"));
    }
}

mod static_sql_template_tests {
    use super::generate_graphql_operations;
    use crate::backend::{BackendKind, resolve_backend};

    fn extract_const_str(generated: &str, const_name: &str) -> String {
        let needle = format!("const {const_name} : & 'static str = ");
        let start = generated
            .find(&needle)
            .unwrap_or_else(|| panic!("missing `{needle}` in generated output"))
            + needle.len();
        let rest = &generated[start..];
        let end = rest
            .find(" ;")
            .unwrap_or_else(|| panic!("unterminated literal for `{const_name}`"));
        let lit: syn::LitStr = syn::parse_str(&rest[..end])
            .unwrap_or_else(|err| panic!("failed to parse `{const_name}` literal: {err}"));
        lit.value()
    }

    #[test]
    fn single_key_entity_emits_exact_static_sql_templates_for_active_backend() {
        let backend = resolve_backend(None, proc_macro2::Span::call_site(), "test").unwrap();
        let policy = super::writable_fixture_arguments();
        let table = if backend == BackendKind::Mssql {
            "dbo.widgets"
        } else {
            "app.widgets"
        };
        let generated = generate_graphql_operations(&syn::parse_quote! {
            #[graphql_entity(table = #table #policy)]
            struct StaticWidget {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                id: String,
                #[graphql_orm(db_column = "order")]
                order_num: i64,
                title: String,
                #[graphql_orm(version = "managed")]
                version: i64,
                updated_at: i64,
            }
        })
        .expect("operations generate")
        .to_string();

        match backend {
            BackendKind::Sqlite => {
                assert_eq!(
                    extract_const_str(&generated, "__GOM_INSERT_SQL"),
                    "INSERT INTO app.widgets (id, \"order\", title) VALUES (?, ?, ?)"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_ID_SQL"),
                    "SELECT id, \"order\", title, version, updated_at FROM app.widgets WHERE id = ?"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_ID_CREATED_SQL"),
                    "SELECT id, \"order\", title, version, updated_at FROM app.widgets WHERE id = ?"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_ID_FOR_UPDATE_SQL"),
                    "SELECT id, \"order\", title, version, updated_at FROM app.widgets WHERE id = ?"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_DELETE_BY_ID_SQL"),
                    "DELETE FROM app.widgets WHERE id = ?"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_PK_PREDICATE_SQL"),
                    "id = ?"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_UPDATE_PREFIX_SQL"),
                    "UPDATE app.widgets SET "
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_UPDATE_WHERE_SQL"),
                    format!(" WHERE id = ? AND \"version\" < {}", i64::MAX)
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_CAS_TABLE_SQL"),
                    "\"app\".\"widgets\""
                );
            }
            BackendKind::Postgres => {
                assert_eq!(
                    extract_const_str(&generated, "__GOM_INSERT_SQL"),
                    "INSERT INTO app.widgets (id, \"order\", title) VALUES ($1, $2, $3)"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_ID_SQL"),
                    "SELECT id, \"order\", title, version, updated_at FROM app.widgets WHERE id = $1"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_ID_CREATED_SQL"),
                    "SELECT id, \"order\", title, version, updated_at FROM app.widgets WHERE id = $1"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_ID_FOR_UPDATE_SQL"),
                    "SELECT id, \"order\", title, version, updated_at FROM app.widgets WHERE id = $1 FOR UPDATE"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_DELETE_BY_ID_SQL"),
                    "DELETE FROM app.widgets WHERE id = $1"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_PK_PREDICATE_SQL"),
                    "id = $1"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_UPDATE_PREFIX_SQL"),
                    "UPDATE app.widgets SET "
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_UPDATE_WHERE_SQL"),
                    format!(" WHERE id = ? AND \"version\" < {}", i64::MAX)
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_CAS_TABLE_SQL"),
                    "\"app\".\"widgets\""
                );
            }
            BackendKind::Mssql => {
                assert_eq!(
                    extract_const_str(&generated, "__GOM_INSERT_SQL"),
                    "INSERT INTO [dbo].[widgets] ([id], [order], [title]) VALUES (@P1, @P2, @P3)"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_ID_SQL"),
                    "SELECT [id], [order], [title], [version], [updated_at] FROM [dbo].[widgets] WHERE [id] = @P1"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_ID_CREATED_SQL"),
                    "SELECT [id], [order], [title], [version], [updated_at] FROM [dbo].[widgets] WITH (UPDLOCK, HOLDLOCK) WHERE [id] = @P1"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_ID_FOR_UPDATE_SQL"),
                    "SELECT [id], [order], [title], [version], [updated_at] FROM [dbo].[widgets] WITH (UPDLOCK, HOLDLOCK) WHERE [id] = @P1"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_DELETE_BY_ID_SQL"),
                    "DELETE FROM [dbo].[widgets] WHERE [id] = @P1"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_PK_PREDICATE_SQL"),
                    "[id] = @P1"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_UPDATE_PREFIX_SQL"),
                    "UPDATE [dbo].[widgets] SET "
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_UPDATE_WHERE_SQL"),
                    format!(" WHERE [id] = ? AND [version] < {}", i64::MAX)
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_CAS_TABLE_SQL"),
                    "[dbo].[widgets]"
                );
            }
        }

        // Static key WHERE clause and static update assignments emit no runtime dialect quoting or format!
        assert!(generated.contains("pub fn __gom_key_where_clause () -> & 'static str"));
        assert!(!generated.contains("dialect . quote_identifier_path"));
        assert!(!generated.contains("set_clauses . push (:: std :: format !"));
    }

    #[test]
    fn composite_key_and_upsert_emit_exact_static_sql_templates() {
        let backend = resolve_backend(None, proc_macro2::Span::call_site(), "test").unwrap();
        let policy = super::writable_fixture_arguments();
        let table = if backend == BackendKind::Mssql {
            "dbo.composite_items"
        } else {
            "app.composite_items"
        };
        let generated = generate_graphql_operations(&syn::parse_quote! {
            #[graphql_entity(
                table = #table,
                repository_mutations = true,
                upsert = "tenant_id, code"
                #policy
            )]
            struct CompositeStaticItem {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                tenant_id: String,
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                code: String,
                label: String,
            }
        })
        .expect("operations generate")
        .to_string();

        match backend {
            BackendKind::Sqlite => {
                assert_eq!(
                    extract_const_str(&generated, "__GOM_COMPOSITE_INSERT_SQL"),
                    "INSERT INTO \"app\".\"composite_items\" (\"tenant_id\", \"code\", \"label\") VALUES (?, ?, ?)"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_INSERT_IF_ABSENT_SQL"),
                    "INSERT INTO \"app\".\"composite_items\" (\"tenant_id\", \"code\", \"label\") VALUES (?, ?, ?) ON CONFLICT (\"tenant_id\", \"code\") DO NOTHING"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_KEY_FOR_UPDATE_SQL"),
                    "SELECT \"tenant_id\", \"code\", \"label\" FROM \"app\".\"composite_items\" WHERE \"tenant_id\" = ? AND \"code\" = ?"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_DELETE_BY_KEY_SQL"),
                    "DELETE FROM \"app\".\"composite_items\" WHERE \"tenant_id\" = ? AND \"code\" = ?"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_UPSERT_SELECT_SQL"),
                    "SELECT tenant_id, code, label FROM app.composite_items WHERE \"tenant_id\" = ? AND \"code\" = ?"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_UPSERT_SQL"),
                    "INSERT INTO \"app\".\"composite_items\" (\"tenant_id\", \"code\", \"label\") VALUES (?, ?, ?) ON CONFLICT (\"tenant_id\", \"code\") DO UPDATE SET \"label\" = EXCLUDED.\"label\""
                );
            }
            BackendKind::Postgres => {
                assert_eq!(
                    extract_const_str(&generated, "__GOM_COMPOSITE_INSERT_SQL"),
                    "INSERT INTO \"app\".\"composite_items\" (\"tenant_id\", \"code\", \"label\") VALUES ($1, $2, $3)"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_INSERT_IF_ABSENT_SQL"),
                    "INSERT INTO \"app\".\"composite_items\" (\"tenant_id\", \"code\", \"label\") VALUES ($1, $2, $3) ON CONFLICT (\"tenant_id\", \"code\") DO NOTHING"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_KEY_FOR_UPDATE_SQL"),
                    "SELECT \"tenant_id\", \"code\", \"label\" FROM \"app\".\"composite_items\" WHERE \"tenant_id\" = $1 AND \"code\" = $2 FOR UPDATE"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_DELETE_BY_KEY_SQL"),
                    "DELETE FROM \"app\".\"composite_items\" WHERE \"tenant_id\" = $1 AND \"code\" = $2"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_UPSERT_SELECT_SQL"),
                    "SELECT tenant_id, code, label FROM app.composite_items WHERE \"tenant_id\" = $1 AND \"code\" = $2 FOR UPDATE"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_UPSERT_SQL"),
                    "INSERT INTO \"app\".\"composite_items\" (\"tenant_id\", \"code\", \"label\") VALUES ($1, $2, $3) ON CONFLICT (\"tenant_id\", \"code\") DO UPDATE SET \"label\" = EXCLUDED.\"label\""
                );
            }
            BackendKind::Mssql => {
                assert_eq!(
                    extract_const_str(&generated, "__GOM_COMPOSITE_INSERT_SQL"),
                    "INSERT INTO [dbo].[composite_items] ([tenant_id], [code], [label]) VALUES (@P1, @P2, @P3)"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_SELECT_BY_KEY_FOR_UPDATE_SQL"),
                    "SELECT [tenant_id], [code], [label] FROM [dbo].[composite_items] WITH (UPDLOCK, HOLDLOCK) WHERE [tenant_id] = @P1 AND [code] = @P2"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_DELETE_BY_KEY_SQL"),
                    "DELETE FROM [dbo].[composite_items] WHERE [tenant_id] = @P1 AND [code] = @P2"
                );
                assert_eq!(
                    extract_const_str(&generated, "__GOM_UPSERT_SELECT_SQL"),
                    "SELECT [tenant_id], [code], [label] FROM [dbo].[composite_items] WITH (UPDLOCK, HOLDLOCK) WHERE [tenant_id] = @P1 AND [code] = @P2"
                );
                assert!(
                    extract_const_str(&generated, "__GOM_INSERT_IF_ABSENT_SQL")
                        .contains("VALUES (@P1, @P2, @P3)")
                );
                assert!(
                    extract_const_str(&generated, "__GOM_UPSERT_SQL")
                        .starts_with("SELECT @P1 AS [tenant_id], @P2 AS [code], @P3 AS [label],")
                );
            }
        }
    }

    /// SQL Server refuses to compare columns of different collations, so the
    /// batch compares such a key with the bind and not with its source copy.
    #[cfg(feature = "mssql")]
    #[test]
    fn mssql_upsert_compares_exact_text_keys_with_their_binds() {
        let upsert = |options: &str, code: &str| {
            let input: syn::DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(
                    table = "dbo.items",
                    plural = "Items",
                    backend = "mssql",
                    schema_policy = "external_writable",
                    unique_composite = "region,code",
                    upsert = "region,code"
                    {options}
                )]
                struct Item {{
                    #[primary_key]
                    id: String,
                    region: String,
                    {code},
                    label: String,
                }}
                "#
            ))
            .unwrap();
            let generated = generate_graphql_operations(&input).unwrap().to_string();
            (
                extract_const_str(&generated, "__GOM_UPSERT_SQL"),
                generated.contains("__GOM_UPSERT_BOUND_COLUMNS"),
            )
        };
        const PROJECTION: &str =
            "SELECT @P1 AS [id], @P2 AS [region], @P3 AS [code], @P4 AS [label], @@TRANCOUNT";
        const SOURCE: &str =
            "WHERE target.[region] = source.[region] AND target.[code] = source.[code];";
        for (options, code, predicate) in [
            ("", "code: String", SOURCE),
            (
                ", exact_string_filters = true",
                "code: String",
                "WHERE target.[region] = @P2 AND target.[code] = @P3;",
            ),
            (
                ", exact_string_filters = true",
                "code: i64",
                "WHERE target.[region] = @P2 AND target.[code] = source.[code];",
            ),
            (
                "",
                "#[graphql_orm(enum_text)] code: Code",
                "WHERE target.[region] = source.[region] AND target.[code] = @P3;",
            ),
        ] {
            let (sql, bound) = upsert(options, code);
            assert!(sql.starts_with(PROJECTION), "{sql}");
            assert!(sql.contains(predicate), "{options} {code}: {sql}");
            assert_eq!(bound, predicate != SOURCE);
            assert!(!sql.contains("COLLATE"), "{sql}");
        }
    }

    #[test]
    fn sort_normalizer_write_sql_keeps_source_and_shadow_in_lockstep_across_backends() {
        let lanes: &[(&str, &str)] = &[
            #[cfg(feature = "sqlite")]
            ("sqlite", ""),
            #[cfg(feature = "postgres")]
            ("postgres", ""),
            #[cfg(feature = "mssql")]
            ("mssql", r#", schema_policy = "external_writable""#),
        ];
        assert!(!lanes.is_empty());

        for &(backend, policy_attr) in lanes {
            let single_input: syn::DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(
                    table = "devices",
                    plural = "Devices",
                    backend = "{backend}",
                    upsert = "hostname",
                    keyset = "ip_address asc, id asc"
                    {policy_attr}
                )]
                struct Device {{
                    #[primary_key]
                    #[sortable]
                    id: String,
                    #[unique]
                    hostname: String,
                    #[sortable]
                    #[graphql_orm(
                        sort_normalizer = graphql_orm::graphql::orm::IpAddrSortNormalizer,
                        sort_column = "ip_address__sort"
                    )]
                    ip_address: Option<String>,
                }}
                "#
            ))
            .unwrap();
            let generated = generate_graphql_operations(&single_input)
                .expect("single-key sort-keyed operations generate")
                .to_string();

            let insert_sql = extract_const_str(&generated, "__GOM_INSERT_SQL");
            assert_eq!(
                insert_sql.contains("ip_address"),
                insert_sql.contains("ip_address__sort"),
                "INSERT SQL parity failed for {backend}: {insert_sql}"
            );
            assert!(
                insert_sql.contains("ip_address__sort"),
                "INSERT SQL missing shadow for {backend}: {insert_sql}"
            );

            let upsert_sql = extract_const_str(&generated, "__GOM_UPSERT_SQL");
            assert_eq!(
                upsert_sql.contains("ip_address"),
                upsert_sql.contains("ip_address__sort"),
                "UPSERT SQL parity failed for {backend}: {upsert_sql}"
            );
            match backend {
                "sqlite" | "postgres" => {
                    assert!(
                        upsert_sql.contains("\"ip_address\" = EXCLUDED.\"ip_address\", \"ip_address__sort\" = EXCLUDED.\"ip_address__sort\""),
                        "UPSERT DO UPDATE SET missing shadow for {backend}: {upsert_sql}"
                    );
                }
                "mssql" => {
                    assert!(
                        upsert_sql.contains("target.[ip_address] = source.[ip_address], target.[ip_address__sort] = source.[ip_address__sort]"),
                        "MSSQL temp-table UPSERT missing shadow for {backend}: {upsert_sql}"
                    );
                }
                _ => unreachable!(),
            }

            // UPDATE assignments emit both source and shadow set clauses.
            let update_start = generated
                .find("fn __gom_push_update_assignments")
                .expect("update helper emitted");
            let update_end = generated[update_start..]
                .find("const __GOM_UPDATE_FIELDS")
                .unwrap()
                + update_start;
            let update_body = &generated[update_start..update_end];
            assert!(
                update_body.contains("changed_fields . push (\"ip_address\")"),
                "UPDATE missing source for {backend}: {update_body}"
            );
            assert!(
                update_body.contains("changed_fields . push (\"ip_address__sort\")"),
                "UPDATE missing shadow for {backend}: {update_body}"
            );

            // Keyset fingerprint and order route to shadow column.
            assert!(
                generated.contains("v1:ip_address__sort:asc:nulls_last,id:asc:nulls_last"),
                "configured keyset fingerprint must name shadow column for {backend}"
            );

            // Composite-key entity: insert, insert_if_absent, upsert, update.
            let composite_input: syn::DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(
                    table = "tenant_devices",
                    plural = "TenantDevices",
                    backend = "{backend}",
                    repository_mutations = true,
                    upsert = "tenant_id, code"
                    {policy_attr}
                )]
                struct TenantDevice {{
                    #[primary_key]
                    #[sortable]
                    #[graphql_orm(auto_generated = false)]
                    tenant_id: String,
                    #[primary_key]
                    #[sortable]
                    #[graphql_orm(auto_generated = false)]
                    code: String,
                    #[sortable]
                    #[graphql_orm(
                        sort_normalizer = graphql_orm::graphql::orm::IpAddrSortNormalizer,
                        sort_column = "ip_address__sort"
                    )]
                    ip_address: String,
                }}
                "#
            ))
            .unwrap();
            let comp_generated = generate_graphql_operations(&composite_input)
                .expect("composite-key sort-keyed operations generate")
                .to_string();
            for const_name in [
                "__GOM_COMPOSITE_INSERT_SQL",
                "__GOM_INSERT_IF_ABSENT_SQL",
                "__GOM_UPSERT_SQL",
            ] {
                let sql = extract_const_str(&comp_generated, const_name);
                assert!(
                    sql.contains("ip_address") && sql.contains("ip_address__sort"),
                    "{const_name} parity failed for {backend}: {sql}"
                );
            }
        }
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod entity_scoped_database_lookup {
    use super::generate_graphql_operations;
    use crate::entity::generate_graphql_entity;

    /// #1616: every generated resolver finds its database through its own
    /// entity, never through a handle looked up by backend type alone.
    #[test]
    fn generated_resolvers_resolve_the_database_of_their_entity() {
        let input: syn::DeriveInput = syn::parse_quote! {
            #[graphql_entity(
                backend = "sqlite",
                table = "notes",
                plural = "Notes",
                node_id
            )]
            struct Note {
                #[primary_key]
                #[sortable]
                #[filterable(type = "string")]
                id: String,
                #[sortable]
                #[filterable(type = "string")]
                title: String,
            }
        };
        for output in [
            generate_graphql_entity(&input).unwrap().to_string(),
            generate_graphql_operations(&input).unwrap().to_string(),
        ] {
            assert!(!output.contains("request_database ::"), "{output}");
            assert!(
                !output.contains("data_opt :: < :: graphql_orm :: db :: Database"),
                "{output}"
            );
        }
        let operations = generate_graphql_operations(&input).unwrap().to_string();
        assert!(
            operations.contains("request_entity_database :: < Note"),
            "{operations}"
        );
    }
}

/// Generated GraphQL create, update and delete of a composite key (#1617).
mod composite_graphql_write_tests {
    use super::generate_graphql_operations;

    fn extract_const_str(generated: &str, const_name: &str) -> String {
        let needle = format!("const {const_name} : & 'static str = ");
        let start = generated
            .find(&needle)
            .unwrap_or_else(|| panic!("missing `{needle}` in generated output"))
            + needle.len();
        let rest = &generated[start..];
        let end = rest
            .find(" ;")
            .unwrap_or_else(|| panic!("unterminated literal for `{const_name}`"));
        syn::parse_str::<syn::LitStr>(&rest[..end])
            .unwrap_or_else(|err| panic!("failed to parse `{const_name}` literal: {err}"))
            .value()
    }

    fn body_of<'a>(generated: &'a str, signature: &str) -> &'a str {
        let start = generated
            .find(signature)
            .unwrap_or_else(|| panic!("generated code missing `{signature}`"));
        let rest = &generated[start..];
        let end = rest[signature.len()..]
            .find("async fn ")
            .map_or(rest.len(), |next| next + signature.len());
        &rest[..end]
    }

    fn lanes() -> Vec<(&'static str, &'static str, &'static str)> {
        let lanes: Vec<(&str, &str, &str)> = vec![
            #[cfg(feature = "sqlite")]
            ("sqlite", "", "batch_lines"),
            #[cfg(feature = "postgres")]
            ("postgres", "", "batch_lines"),
            #[cfg(feature = "mssql")]
            (
                "mssql",
                r#", schema_policy = "external_writable""#,
                "dbo.batch_lines",
            ),
        ];
        assert!(!lanes.is_empty());
        lanes
    }

    fn generated(backend: &str, policy: &str, table: &str, options: &str) -> String {
        let input: syn::DeriveInput = syn::parse_str(&format!(
            r#"
            #[graphql_entity(
                backend = "{backend}",
                table = "{table}",
                plural = "BatchLines",
                default_sort = "batch_no ASC, line_no ASC"
                {policy}
                {options}
            )]
            struct BatchLine {{
                #[primary_key]
                #[sortable]
                batch_no: String,
                #[primary_key]
                #[sortable]
                line_no: i64,
                note: String,
                #[graphql_orm(version = "managed", default = "0")]
                version: i64,
            }}
            "#
        ))
        .unwrap();
        generate_graphql_operations(&input)
            .unwrap_or_else(|error| panic!("{backend}: {error}"))
            .to_string()
    }

    #[test]
    fn selected_shapes_emit_key_addressed_resolvers_and_exact_key_sql() {
        for (backend, policy, table) in lanes() {
            let generated = generated(
                backend,
                policy,
                table,
                r#", mutation_shapes = "create,update,delete""#,
            );
            let (insert, select_for_update, created_readback, delete, update_prefix, update_where) =
                match backend {
                    "sqlite" => (
                        "INSERT INTO batch_lines (version, batch_no, line_no, note) VALUES (0, ?, ?, ?)",
                        "SELECT \"batch_no\", \"line_no\", \"note\", \"version\" FROM \"batch_lines\" WHERE \"batch_no\" = ? AND \"line_no\" = ?",
                        "SELECT \"batch_no\", \"line_no\", \"note\", \"version\" FROM \"batch_lines\" WHERE \"batch_no\" = ? AND \"line_no\" = ?",
                        "DELETE FROM \"batch_lines\" WHERE \"batch_no\" = ? AND \"line_no\" = ?",
                        "UPDATE \"batch_lines\" SET ",
                        " WHERE \"batch_no\" = ? AND \"line_no\" = ? AND \"version\" < 9223372036854775807",
                    ),
                    "postgres" => (
                        "INSERT INTO batch_lines (version, batch_no, line_no, note) VALUES (0, $1, $2, $3)",
                        "SELECT \"batch_no\", \"line_no\", \"note\", \"version\" FROM \"batch_lines\" WHERE \"batch_no\" = $1 AND \"line_no\" = $2 FOR UPDATE",
                        "SELECT \"batch_no\", \"line_no\", \"note\", \"version\" FROM \"batch_lines\" WHERE \"batch_no\" = $1 AND \"line_no\" = $2",
                        "DELETE FROM \"batch_lines\" WHERE \"batch_no\" = $1 AND \"line_no\" = $2",
                        "UPDATE \"batch_lines\" SET ",
                        " WHERE \"batch_no\" = ? AND \"line_no\" = ? AND \"version\" < 9223372036854775807",
                    ),
                    _ => (
                        "INSERT INTO [dbo].[batch_lines] ([version], [batch_no], [line_no], [note]) VALUES (0, @P1, @P2, @P3)",
                        "SELECT [batch_no], [line_no], [note], [version] FROM [dbo].[batch_lines] WITH (UPDLOCK, HOLDLOCK) WHERE [batch_no] = @P1 AND [line_no] = @P2",
                        "SELECT [batch_no], [line_no], [note], [version] FROM [dbo].[batch_lines] WITH (UPDLOCK, HOLDLOCK) WHERE [batch_no] = @P1 AND [line_no] = @P2",
                        "DELETE FROM [dbo].[batch_lines] WHERE [batch_no] = @P1 AND [line_no] = @P2",
                        "UPDATE [dbo].[batch_lines] SET ",
                        " WHERE [batch_no] = ? AND [line_no] = ? AND [version] < 9223372036854775807",
                    ),
                };
            assert_eq!(
                extract_const_str(&generated, "__GOM_INSERT_SQL"),
                insert,
                "{backend}"
            );
            assert_eq!(
                extract_const_str(&generated, "__GOM_SELECT_BY_KEY_FOR_UPDATE_SQL"),
                select_for_update,
                "{backend}"
            );
            assert_eq!(
                extract_const_str(&generated, "__GOM_SELECT_BY_KEY_CREATED_SQL"),
                created_readback,
                "{backend}"
            );
            assert_eq!(
                extract_const_str(&generated, "__GOM_DELETE_BY_KEY_SQL"),
                delete,
                "{backend}"
            );
            assert_eq!(
                extract_const_str(&generated, "__GOM_COMPOSITE_UPDATE_PREFIX_SQL"),
                update_prefix,
                "{backend}"
            );
            assert_eq!(
                extract_const_str(&generated, "__GOM_COMPOSITE_UPDATE_WHERE_SQL"),
                update_where,
                "{backend}"
            );

            let update = body_of(&generated, "async fn update (");
            assert!(update.contains("key : BatchLineKey"), "{backend}: {update}");
            assert!(
                update.contains("__run_generated_composite_update ::"),
                "{backend}: {update}"
            );
            let delete = body_of(&generated, "async fn delete (");
            assert!(delete.contains("key : BatchLineKey"), "{backend}: {delete}");
            assert!(
                delete.contains("__run_generated_composite_delete ::"),
                "{backend}: {delete}"
            );
            let create = body_of(&generated, "async fn create (");
            assert!(
                create.contains("__composite_fetch_by_key_locking ::")
                    && create.contains("RowLockMode :: CreatedRowReadback"),
                "{backend}: {create}"
            );
            for absent in [
                "async fn upsert (",
                "async fn update_many (",
                "async fn delete_many (",
                "WritesUnavailable",
                "GeneratedSingleKeyRepository for BatchLine",
            ] {
                assert!(!generated.contains(absent), "{backend}: {absent}");
            }
            assert!(generated.contains("GeneratedCompositeUpdate for BatchLine"));
            assert!(generated.contains("GeneratedCompositeDelete for BatchLine"));
            assert!(generated.contains("GeneratedCompositeKeyRepository for BatchLine"));
        }
    }

    #[test]
    fn composite_write_keys_cover_the_complete_key() {
        for (backend, policy, table) in lanes() {
            for options in ["", r#", mutation_shapes = "delete""#] {
                let generated = generated(backend, policy, table, options);
                let start = generated
                    .find("fn __gom_write_key (& self)")
                    .unwrap_or_else(|| panic!("{backend}: write key"));
                let body = &generated[start..start + 400];
                assert!(
                    body.contains("composite_key_id")
                        && body.contains("batch_no : entity . batch_no . clone ()")
                        && body.contains("line_no : entity . line_no . clone ()"),
                    "{backend}{options}: {body}"
                );
            }
        }
    }

    /// #1617 review: `#[primary_key]` on a skipped or relation field must
    /// refuse expansion under `mutation_shapes` instead of silently dropping
    /// the component (3-key) or collapsing the key to single-key writes (2-key).
    #[test]
    fn mutation_shapes_refuse_skipped_or_relation_key_components() {
        let skipped = "#[primary_key]\n#[skip_db]\nextra: String,";
        let relation = "#[primary_key]\n#[relation(target = \"Batch\", from = \"batch_no\", to = \"id\")]\nbatch: Option<Batch>,";
        for (backend, policy, table) in lanes() {
            for (label, component) in [("skip_db", skipped), ("relation", relation)] {
                for (arity, line_key) in [("2-key", ""), ("3-key", "#[primary_key]\n")] {
                    let input: syn::DeriveInput = syn::parse_str(&format!(
                        r#"
                        #[graphql_entity(
                            backend = "{backend}",
                            table = "{table}",
                            plural = "BatchLines",
                            default_sort = "batch_no ASC"
                            {policy},
                            mutation_shapes = "create,update,delete"
                        )]
                        struct BatchLine {{
                            #[primary_key]
                            #[sortable]
                            batch_no: String,
                            {line_key}
                            line_no: i64,
                            {component}
                            note: String,
                        }}
                        "#
                    ))
                    .unwrap();
                    let error = generate_graphql_operations(&input)
                        .map(|_| ())
                        .expect_err(&format!("{backend} {arity} {label} must be refused"));
                    assert_eq!(
                        error.to_string(),
                        "composite GraphQL mutation primary-key fields must be persisted scalar fields, not relations or skipped fields",
                        "{backend} {arity} {label}"
                    );
                }
            }
        }
    }

    /// Composite update and delete address the row with `key`, so a transient
    /// argument named `id` does not collide with a generated argument.
    #[test]
    fn composite_transient_input_may_be_named_id() {
        for (backend, policy, table) in lanes() {
            for on in ["update", "delete"] {
                let generated = generated(
                    backend,
                    policy,
                    table,
                    &format!(
                        r#", mutation_shapes = "create,update,delete", transient_input(type = "LineAudit", on = "{on}", name = "id")"#
                    ),
                );
                let body = body_of(&generated, &format!("async fn {on} ("));
                assert!(
                    body.contains("key : BatchLineKey")
                        && body.contains("# [graphql (name = \"id\" , desc = \"Transient input"),
                    "{backend} {on}: {body}"
                );
            }
        }
    }

    #[test]
    fn omitted_shapes_keep_composite_entities_without_graphql_writes() {
        for (backend, policy, table) in lanes() {
            for options in ["", ", repository_mutations = true"] {
                let generated = generated(backend, policy, table, options);
                for absent in [
                    "async fn create (",
                    "async fn update (",
                    "async fn delete (",
                    "GeneratedCompositeUpdate for",
                    "GeneratedCompositeDelete for",
                ] {
                    assert!(!generated.contains(absent), "{backend}{options}: {absent}");
                }
                if backend != "mssql" {
                    assert!(
                        generated.contains("gomBatchLineWritesUnavailable"),
                        "{backend}{options}"
                    );
                }
            }
        }
    }
}

mod create_acknowledge_tests {
    //! `create_acknowledge = true` (#1618) adds the replay surface only to the
    //! entities that declare it.
    use super::generate_graphql_operations;

    fn lanes() -> Vec<(&'static str, &'static str)> {
        let lanes: Vec<(&str, &str)> = vec![
            #[cfg(feature = "sqlite")]
            ("sqlite", ""),
            #[cfg(feature = "postgres")]
            ("postgres", ""),
            #[cfg(feature = "mssql")]
            ("mssql", r#", schema_policy = "external_writable""#),
        ];
        assert!(!lanes.is_empty());
        lanes
    }

    /// A standard single-key, a composite-key (#1617) and an append-only
    /// composite-key entity.
    fn shapes() -> [(&'static str, &'static str, &'static str); 3] {
        [
            (
                "Ticket",
                "",
                "#[primary_key] #[sortable] id: String, title: String,",
            ),
            (
                "Line",
                r#", mutation_shapes = "create,update,delete", default_sort = "batch_no ASC""#,
                "#[primary_key] #[sortable] batch_no: String, #[primary_key] line_no: i64, note: String,",
            ),
            (
                "Entry",
                ", append_only = true",
                "#[primary_key] #[sortable] stream: String, #[primary_key] seq: i64, body: String,",
            ),
        ]
    }

    fn generated(backend: &str, policy: &str, name: &str, options: &str, fields: &str) -> String {
        let input: syn::DeriveInput = syn::parse_str(&format!(
            r#"
            #[graphql_entity(
                backend = "{backend}",
                table = "replay_rows",
                plural = "{name}s"
                {policy}
                {options}
            )]
            struct {name} {{ {fields} }}
            "#
        ))
        .unwrap();
        generate_graphql_operations(&input)
            .unwrap_or_else(|error| panic!("{backend} {name}: {error}"))
            .to_string()
    }

    #[test]
    fn create_receipt_uses_a_dedicated_output_and_signature() {
        for (backend, policy) in lanes() {
            for (name, options, fields) in shapes() {
                let options = format!(r#"{options}, create_receipt = "host::Receipt""#);
                let tokens = generated(backend, policy, name, &options, fields);
                assert!(tokens.contains(&format!("Create{name}ReceiptResult")));
                assert!(tokens.contains("create_receipt="));
                assert!(!tokens.contains("__release_graphql_replayed_mutation_output"));
            }
        }
    }

    #[test]
    fn undeclared_entities_keep_their_result_shape_and_signature() {
        for (backend, policy) in lanes() {
            for (name, options, fields) in shapes() {
                let generated = generated(backend, policy, name, options, fields);
                for absent in [
                    "replayed",
                    "CreateAcknowledge",
                    "create_acknowledge",
                    "__GOM_CREATE_ACKNOWLEDGE",
                    "__release_graphql_replayed_mutation_output",
                ] {
                    assert!(
                        !generated.contains(absent),
                        "{backend} {name}: unexpected {absent}"
                    );
                }
            }
        }
    }

    #[test]
    fn declared_entities_arm_the_create_and_re_read_its_replay() {
        for (backend, policy) in lanes() {
            for (name, options, fields) in shapes() {
                let options = format!("{options}, create_acknowledge = true");
                let generated = generated(backend, policy, name, &options, fields);
                for present in [
                    "pub replayed : bool".to_owned(),
                    "replayed : __gom_replayed".to_owned(),
                    "const __GOM_CREATE_ACKNOWLEDGE : bool = true ;".to_owned(),
                    format!("CreateAcknowledge for {name} {{ type Key = {name}Key ; }}"),
                    "__release_graphql_replayed_mutation_output".to_owned(),
                    "create_acknowledge=true".to_owned(),
                    // The in-transaction existence check reuses the created-row readback.
                    if name == "Entry" {
                        "__append_only_fetch_created_by_key".to_owned()
                    } else {
                        "RowLockMode :: CreatedRowReadback".to_owned()
                    },
                ] {
                    assert!(
                        generated.contains(&present),
                        "{backend} {name}: missing {present}"
                    );
                }
                // Update, delete and refusal results report a write; an
                // append-only result is built only by its create.
                assert_eq!(
                    generated.contains("replayed : false"),
                    name != "Entry",
                    "{backend} {name}"
                );
                // The trait is implemented once per entity.
                assert_eq!(
                    generated.matches("CreateAcknowledge for").count(),
                    1,
                    "{backend} {name}"
                );
            }
        }
    }
}

mod conditional_propagation_expansion {
    use super::*;

    #[test]
    fn hidden_source_pair_checks_every_backend() {
        for backend in crate::backend::enabled_backends() {
            let backend = backend.name();
            let policy = if backend == "mssql" {
                r#", schema_policy = "external_writable""#
            } else {
                ""
            };
            let input: syn::DeriveInput = syn::parse_str(&format!(r#"
                #[graphql_entity(backend = "{backend}", table = "entries", plural = "Entries"{policy})]
                struct Entry {{
                    #[primary_key] #[sortable] id: i32,
                    target_id: i32,
                    #[graphql(skip)] #[graphql_orm(read = false, subscribe = false)]
                    partition: String,
                    #[graphql(skip)] #[graphql_orm(read = false)]
                    #[relation(target = "Parent", from = ["target_id", "partition"], to = ["id", "tenant"],
                               propagate_change = "up", emit_fk = false,
                               hidden_source_key(from = "partition", to = "tenant"))]
                    parent: Option<Parent>,
                }}
            "#)).unwrap();
            let tokens = generate_graphql_operations(&input).unwrap().to_string();
            assert!(tokens.contains("HiddenSource"));
            assert!(tokens.contains("marked : & [false , true]"));
            assert!(!tokens.contains("propagate_relation_transition_hop"));
            assert!(!tokens.contains("__record_relation_write"));
        }
    }

    #[test]
    fn conditional_propagation_hoists_hop_logic_and_normalizes_target_conditions_per_backend() {
        let lanes: &[(&str, &str, &str, &str)] = &[
            #[cfg(feature = "sqlite")]
            ("sqlite", "", "\"TIER_CODE\"", "false"),
            #[cfg(feature = "postgres")]
            ("postgres", "", "\"tier_code\"", "true"),
            #[cfg(feature = "mssql")]
            (
                "mssql",
                ", schema_policy = \"external_writable\"",
                "\"TIER_CODE\"",
                "false",
            ),
        ];
        assert!(!lanes.is_empty());
        for &(backend, policy, expected_target_member, expected_case_sensitive) in lanes {
            let input: syn::DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(
                    backend = "{backend}",
                    table = "cond_items",
                    plural = "CondItems"
                    {policy}
                )]
                struct CondItem {{
                    #[primary_key]
                    #[graphql_orm(auto_generated = false)]
                    #[sortable]
                    id: i32,
                    parent_id: i32,
                    kind: i32,
                    #[graphql(skip)]
                    #[relation(
                        target = "CondParent",
                        from = "parent_id",
                        to = "id",
                        source_condition(field = "kind", equals = 2),
                        target_condition(column = "TIER_CODE", equals = "gold"),
                        propagate_change = "up",
                        emit_fk = false
                    )]
                    parent: Option<CondParent>,
                }}
                "#
            ))
            .unwrap();
            let generated = generate_graphql_operations(&input)
                .unwrap_or_else(|error| panic!("{backend}: {error}"))
                .to_string();
            for present in [
                "PropagationEdge",
                "propagate_relation_hop",
                "PropagationCondition",
                "PropagationConditionValue :: Int (2i64)",
                "PropagationConditionValue :: String (\"gold\")",
                "ToPropagationSqlValue :: to_propagation_sql_value (& entity . kind)",
                expected_target_member,
                expected_case_sensitive,
            ] {
                assert!(
                    generated.contains(present),
                    "{backend}: missing `{present}` in:\n{generated}"
                );
            }
            assert!(
                !generated.contains("for parent_entity in"),
                "{backend}: propagation loop must stay hoisted in runtime helper (#677)"
            );
        }
    }

    #[test]
    fn rejects_invalid_or_hidden_source_condition_for_upward_propagation() {
        let (backend, policy) = if cfg!(feature = "sqlite") {
            ("sqlite", "")
        } else if cfg!(feature = "postgres") {
            ("postgres", "")
        } else {
            ("mssql", ", schema_policy = \"external_writable\"")
        };
        for (fields, expected) in [
            (
                r#"
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                id: i32,
                parent_id: i32,
                #[graphql(skip)]
                #[relation(target = "Parent", from = "parent_id", to = "id", source_condition(field = "missing", equals = 1), propagate_change = "up", emit_fk = false)]
                parent: Option<Parent>,
                "#,
                "references unknown field 'missing'",
            ),
            (
                r#"
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                id: i32,
                parent_id: i32,
                kind: i32,
                #[graphql(skip)]
                #[relation(target = "Parent", from = "parent_id", to = "id", source_condition(field = "kind", equals = "bad"), propagate_change = "up", emit_fk = false)]
                parent: Option<Parent>,
                "#,
                "does not match the source field type",
            ),
            (
                r#"
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                id: i32,
                parent_id: i32,
                #[graphql_orm(private)]
                kind: i32,
                #[graphql(skip)]
                #[relation(target = "Parent", from = "parent_id", to = "id", source_condition(field = "kind", equals = 1), propagate_change = "up", emit_fk = false)]
                parent: Option<Parent>,
                "#,
                "must be statically GraphQL-readable and subscribable",
            ),
            (
                r#"
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                id: i32,
                parent_id: i32,
                #[graphql_orm(subscribe = false)]
                kind: i32,
                #[graphql(skip)]
                #[relation(target = "Parent", from = "parent_id", to = "id", source_condition(field = "kind", equals = 1), propagate_change = "up", emit_fk = false)]
                parent: Option<Parent>,
                "#,
                "must be statically GraphQL-readable and subscribable",
            ),
        ] {
            let input: syn::DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(backend = "{backend}", table = "items", plural = "Items" {policy})]
                struct Item {{ {fields} }}
                "#
            ))
            .unwrap();
            let error = generate_graphql_operations(&input)
                .expect_err("expected refusal")
                .to_string();
            assert!(
                error.contains(expected),
                "expected `{expected}`, got `{error}`"
            );
        }
    }
}

#[cfg(test)]
mod mssql_identity_pk_tests {
    #[cfg(feature = "mssql")]
    use super::generate_graphql_operations;
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]
    use crate::entity::generate_graphql_entity;

    #[test]
    #[cfg(feature = "sqlite")]
    fn refuses_mssql_identity_on_sqlite_backend() {
        let input: syn::DeriveInput = syn::parse_quote! {
            #[repository_entity(
                backend = "sqlite",
                table = "items",
                plural = "Items",
                schema_policy = "external_writable"
            )]
            struct Item {
                #[primary_key]
                #[graphql_orm(auto_generated = "mssql_identity")]
                id: i32,
                label: String,
            }
        };
        let err = generate_graphql_entity(&input)
            .expect_err("sqlite must refuse mssql_identity")
            .to_string();
        assert!(err.contains("requires backend = \"mssql\""), "{err}");
    }

    #[test]
    #[cfg(feature = "postgres")]
    fn refuses_mssql_identity_on_postgres_backend() {
        let input: syn::DeriveInput = syn::parse_quote! {
            #[repository_entity(
                backend = "postgres",
                table = "items",
                plural = "Items",
                schema_policy = "external_writable"
            )]
            struct Item {
                #[primary_key]
                #[graphql_orm(auto_generated = "mssql_identity")]
                id: i32,
                label: String,
            }
        };
        let err = generate_graphql_entity(&input)
            .expect_err("postgres must refuse mssql_identity")
            .to_string();
        assert!(err.contains("requires backend = \"mssql\""), "{err}");
    }

    #[test]
    #[cfg(feature = "mssql")]
    fn emits_scope_identity_insert_without_pk_binding_or_uuid() {
        let input: syn::DeriveInput = syn::parse_quote! {
            #[repository_entity(
                backend = "mssql",
                table = "dbo.Items",
                plural = "Items",
                schema_policy = "external_writable"
            )]
            struct Item {
                #[primary_key]
                #[graphql_orm(auto_generated = "mssql_identity")]
                id: i32,
                label: String,
            }
        };
        let entity_tokens = generate_graphql_entity(&input)
            .expect("entity derive should accept mssql_identity")
            .to_string();
        assert!(
            entity_tokens.contains("is_generated : true"),
            "{entity_tokens}"
        );
        assert!(
            !entity_tokens.contains("IDENTITY_INSERT"),
            "{entity_tokens}"
        );

        let ops_tokens = generate_graphql_operations(&input)
            .expect("operations derive should accept mssql_identity")
            .to_string();
        assert!(
            ops_tokens.contains(
                "IF COALESCE(COLUMNPROPERTY(OBJECT_ID(N'[dbo].[Items]'), N'id', 'IsIdentity'), 0) <> 1 THROW 50000, N'graphql-orm: declared mssql_identity primary key is not an IDENTITY column', 1; INSERT INTO [dbo].[Items] ([label]) VALUES (@P1); SELECT CAST(SCOPE_IDENTITY() AS BIGINT) AS [__gom_identity]"
            ),
            "{ops_tokens}"
        );
        assert!(
            ops_tokens.contains("const __GOM_MSSQL_IDENTITY : bool = true"),
            "{ops_tokens}"
        );
        assert!(
            ops_tokens.contains("__convert_mssql_identity"),
            "{ops_tokens}"
        );
        assert!(
            ops_tokens.contains(
                "const __GOM_CREATE_MUTATION_FIELDS : & 'static [& 'static str] = & [\"label\"]"
            ),
            "{ops_tokens}"
        );
        assert!(
            !ops_tokens.contains("Uuid :: new_v4"),
            "identity insert must not generate UUIDs: {ops_tokens}"
        );
        assert!(
            !ops_tokens.contains("IDENTITY_INSERT"),
            "identity insert must never emit IDENTITY_INSERT: {ops_tokens}"
        );
    }

    #[test]
    #[cfg(feature = "mssql")]
    fn emits_default_values_insert_when_no_writable_non_pk_columns_exist() {
        let input: syn::DeriveInput = syn::parse_quote! {
            #[repository_entity(
                backend = "mssql",
                table = "dbo.SequenceTickets",
                plural = "SequenceTickets",
                schema_policy = "external_writable"
            )]
            struct SequenceTicket {
                #[primary_key]
                #[graphql_orm(auto_generated = "mssql_identity")]
                id: i64,
                #[graphql_orm(write = false)]
                issued_label: String,
            }
        };
        let ops_tokens = generate_graphql_operations(&input)
            .expect("zero-column identity insert should compile")
            .to_string();
        assert!(
            ops_tokens.contains(
                "IF COALESCE(COLUMNPROPERTY(OBJECT_ID(N'[dbo].[SequenceTickets]'), N'id', 'IsIdentity'), 0) <> 1 THROW 50000, N'graphql-orm: declared mssql_identity primary key is not an IDENTITY column', 1; INSERT INTO [dbo].[SequenceTickets] DEFAULT VALUES; SELECT CAST(SCOPE_IDENTITY() AS BIGINT) AS [__gom_identity]"
            ),
            "{ops_tokens}"
        );
    }

    #[test]
    #[cfg(feature = "mssql")]
    fn quotes_mssql_identity_guard_table_and_column_identifiers_safely() {
        assert_eq!(
            crate::backend::mssql_object_id_path("[dbo].[Items]"),
            "[dbo].[Items]"
        );
        assert_eq!(crate::backend::mssql_object_id_path("Items"), "[Items]");
        assert_eq!(
            crate::backend::mssql_object_id_path("\"dbo\".\"O'Brien]Items\""),
            "[dbo].[O'Brien]]Items]"
        );
        assert_eq!(
            crate::backend::mssql_nstring_literal(&crate::backend::mssql_object_id_path(
                "\"dbo\".\"O'Brien]Items\""
            )),
            "N'[dbo].[O''Brien]]Items]'"
        );
        assert_eq!(
            crate::backend::mssql_nstring_literal(&crate::backend::identifier_part_name(
                crate::backend::BackendKind::Mssql,
                "[item's]]id]"
            )),
            "N'item''s]id'"
        );

        let input: syn::DeriveInput = syn::parse_quote! {
            #[repository_entity(
                backend = "mssql",
                table = "UnqualifiedItems",
                plural = "UnqualifiedItems",
                schema_policy = "external_writable"
            )]
            struct UnqualifiedItem {
                #[primary_key]
                #[graphql_orm(auto_generated = "mssql_identity", db_column = "item_id")]
                id: i32,
                label: String,
            }
        };
        let ops_tokens = generate_graphql_operations(&input)
            .expect("unqualified table with custom db_column should compile")
            .to_string();
        assert!(
            ops_tokens.contains("OBJECT_ID(N'[UnqualifiedItems]'), N'item_id', 'IsIdentity'"),
            "{ops_tokens}"
        );
    }

    #[test]
    #[cfg(feature = "mssql")]
    fn accepts_single_pk_mutation_shapes_create_and_create_acknowledge() {
        let input: syn::DeriveInput = syn::parse_quote! {
            #[graphql_entity(
                backend = "mssql",
                table = "dbo.AckItems",
                plural = "AckItems",
                schema_policy = "external_writable",
                mutation_shapes = "create",
                create_acknowledge = true,
                auth = "none"
            )]
            struct AckItem {
                #[primary_key]
                #[graphql_orm(auto_generated = "mssql_identity")]
                id: i32,
                label: String,
            }
        };
        let ops_tokens = generate_graphql_operations(&input)
            .expect("single-PK mutation_shapes=create + create_acknowledge should compile")
            .to_string();
        assert!(
            ops_tokens.contains("const __GOM_MSSQL_IDENTITY : bool = true"),
            "{ops_tokens}"
        );
        assert!(
            ops_tokens.contains("const __GOM_CREATE_ACKNOWLEDGE : bool = true"),
            "{ops_tokens}"
        );
    }

    #[test]
    #[cfg(feature = "mssql")]
    fn refuses_invalid_mssql_identity_declarations() {
        let cases: &[(&str, &str)] = &[
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: i32,
                    label: String,
                }
                "#,
                "requires schema_policy = \"external_writable\"",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_read_only")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: i32,
                    label: String,
                }
                "#,
                "requires schema_policy = \"external_writable\"",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: i32,
                    #[primary_key]
                    #[graphql_orm(auto_generated = false)]
                    tenant: i32,
                    label: String,
                }
                "#,
                "requires a single-column primary key",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: String,
                    label: String,
                }
                "#,
                "requires a non-nullable signed integer primary key of type i16, i32, or i64",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: Option<i32>,
                    label: String,
                }
                "#,
                "requires a non-nullable signed integer primary key of type i16, i32, or i64",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: u16,
                    label: String,
                }
                "#,
                "requires a non-nullable signed integer primary key of type i16, i32, or i64",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: u32,
                    label: String,
                }
                "#,
                "requires a non-nullable signed integer primary key of type i16, i32, or i64",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: u64,
                    label: String,
                }
                "#,
                "requires a non-nullable signed integer primary key of type i16, i32, or i64",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = false)]
                    id: i32,
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    seq: i32,
                }
                "#,
                "may only be declared on a single-column primary key field",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable", upsert = "code")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: i32,
                    #[unique]
                    code: String,
                    label: String,
                }
                "#,
                "cannot be combined with upsert",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable", repository_mutations = true)]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: i32,
                    label: String,
                }
                "#,
                "cannot be combined with repository_mutations",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable", schema_only = true)]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: i32,
                    label: String,
                }
                "#,
                "is not supported on schema_only entities",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity", version)]
                    id: i64,
                    label: String,
                }
                "#,
                "cannot be combined with version",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity", json)]
                    id: i32,
                    label: String,
                }
                "#,
                "cannot be combined with non-integer field annotations",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[date_field]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: i32,
                    label: String,
                }
                "#,
                "cannot be combined with non-integer field annotations",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[boolean_field]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: i32,
                    label: String,
                }
                "#,
                "cannot be combined with non-integer field annotations",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity", decimal(precision = 10, scale = 2))]
                    id: i32,
                    label: String,
                }
                "#,
                "decimal metadata is only valid on rust_decimal::Decimal fields",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity", enum_text)]
                    id: i32,
                    label: String,
                }
                "#,
                "enum_text requires a field whose type is an async-graphql Enum or Option of one",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity", mssql_type = "BIGINT")]
                    id: i32,
                    label: String,
                }
                "#,
                "only supports mssql_type = \"INT\"",
            ),
            (
                r#"
                #[repository_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = true, auto_generated = "mssql_identity")]
                    id: i32,
                    label: String,
                }
                "#,
                "auto_generated may only be declared once per field",
            ),
            (
                r#"
                #[graphql_entity(backend = "mssql", table = "dbo.Items", plural = "Items", schema_policy = "external_writable", mutation_shapes = "create")]
                struct Item {
                    #[primary_key]
                    #[graphql_orm(auto_generated = "mssql_identity")]
                    id: i32,
                    #[primary_key]
                    #[graphql_orm(auto_generated = false)]
                    tenant: i32,
                    label: String,
                }
                "#,
                "requires a single-column primary key",
            ),
        ];

        for (source, expected) in cases {
            let input: syn::DeriveInput = syn::parse_str(source).unwrap();
            let err = generate_graphql_entity(&input)
                .expect_err("expected refusal")
                .to_string();
            assert!(
                err.contains(expected),
                "expected `{expected}` for:\n{source}\ngot: `{err}`"
            );
        }

        // `mutation_shapes = "upsert"` on an `mssql_identity` entity is also refused in operations derive.
        let upsert_shape_input: syn::DeriveInput = syn::parse_quote! {
            #[graphql_entity(
                backend = "mssql",
                table = "dbo.Items",
                plural = "Items",
                schema_policy = "external_writable",
                mutation_shapes = "upsert"
            )]
            struct Item {
                #[primary_key]
                #[graphql_orm(auto_generated = "mssql_identity")]
                id: i32,
                label: String,
            }
        };
        let err = generate_graphql_operations(&upsert_shape_input)
            .expect_err("mutation_shapes = \"upsert\" must be refused without upsert")
            .to_string();
        assert!(
            err.contains("mutation_shapes selects unavailable upsert mutation"),
            "{err}"
        );
    }
}

#[cfg(feature = "sqlite")]
#[test]
fn create_preparation_is_explicit_and_limited_to_standalone_creates() {
    let generate = |on: &str, prepare: &str, extra: &str| {
        let input = syn::parse_str(&format!(
            r#"#[graphql_entity(backend = "sqlite", table = "notes",
                transient_input(type = "Review", on = "{on}", required = false {prepare}))]
            struct Note {{
                #[primary_key] #[sortable] id: String, title: String, {extra}
            }}"#
        ))
        .unwrap();
        generate_graphql_operations(&input).map(|tokens| tokens.to_string())
    };
    let opt_in = r#", prepare_create = "review::prepare""#;
    let default = generate("create", "", "").unwrap();
    assert!(default.contains("__run_generated_create_with_transient"));
    assert!(!default.contains("prepare_create=true"));
    let prepared = generate("create,update", opt_in, "").unwrap();
    assert!(prepared.contains("__run_generated_prepared_create"));
    assert!(prepared.contains("prepare_create=true"));
    assert!(prepared.contains("__run_generated_update_with_transient"));
    for error in [
        generate("update", opt_in, "").unwrap_err(),
        generate("create", opt_in, r#"#[relation(target = "Line", from = "id", to = "note_id", multiple, nested_create)] lines: Vec<Line>,"#).unwrap_err(),
    ] {
        assert!(error.to_string().contains("standalone create"), "{error}");
    }
}

#[cfg(feature = "sqlite")]
#[test]
fn create_receipt_rejects_ambiguous_or_unavailable_create_contracts() {
    for (options, fields, expected) in [
        ("create_acknowledge = true", "", "mutually exclusive"),
        (r#"create_receipt = "Other""#, "", "only be declared once"),
        (r#"mutation_shapes = "delete""#, "", "standalone"),
        (
            "",
            r#"#[relation(target = "Line", from = "id", to = "note_id", multiple, nested_create)] lines: Vec<Line>,"#,
            "standalone",
        ),
    ] {
        let input = syn::parse_str(&format!(
            r#"#[graphql_entity(backend = "sqlite", table = "notes", create_receipt = "Receipt", {options})]
            struct Note {{
                #[primary_key] #[sortable] id: String, title: String, {fields}
            }}"#
        )).unwrap();
        let err = generate_graphql_operations(&input).unwrap_err().to_string();
        assert!(err.contains(expected), "{err}");
    }
}

#[cfg(feature = "mssql")]
#[test]
fn external_create_receipt_selects_pre_checkout_runner() {
    let generate = |options: &str| {
        let input = syn::parse_str(&format!(
            r#"#[graphql_entity(backend = "mssql", schema_policy = "external_writable",
            table = "dbo.notes", external_create_receipt = "Receipt", {options})]
            struct Note {{
                #[primary_key] #[sortable] id: String, title: String,
            }}"#
        ))
        .unwrap();
        generate_graphql_operations(&input).map(|tokens| tokens.to_string())
    };
    let tokens = generate("").unwrap();
    assert!(tokens.contains("__run_generated_external_receipt_create"));
    assert!(tokens.contains("external_create_receipt="));
    for option in [
        "create_acknowledge = true",
        r#"create_receipt = "Other""#,
        r#"external_create_receipt = "Other""#,
        r#"mutation_shapes = "delete""#,
    ] {
        assert!(generate(option).is_err(), "{option}");
    }
}

#[cfg(feature = "sqlite")]
#[test]
fn external_create_receipt_requires_sql_server() {
    let input = syn::parse_quote! {
        #[graphql_entity(backend = "sqlite", table = "notes", external_create_receipt = "Receipt")]
        struct Note {
            #[primary_key] #[sortable] id: String, title: String,
        }
    };
    let error = generate_graphql_operations(&input).unwrap_err().to_string();
    assert!(error.contains("requires SQL Server"), "{error}");
}
