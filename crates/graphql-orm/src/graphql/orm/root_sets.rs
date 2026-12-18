//! Runtime metadata, validation, and error types for multi-backend composed
//! GraphQL root sets emitted by [`crate::compose_schema_roots!`].
//!
//! Each root set in a composed schema binds its own backend marker,
//! [`SchemaPolicy`], entity list, and generated exposure rules. All
//! descriptors in this module are informative only and grant no resolver,
//! field, row, or database authority.

use std::any::TypeId;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;

use super::root_fields::undeclared_root_fields;
use super::{
    EntityMetadata, GraphqlOperationCatalogError, GraphqlSemanticEntitySource,
    GraphqlSemanticError, KeysetReadPolicyError, OrmBackend, SchemaPolicy,
};

/// Effective generated root exposure for one entity in a composed root set.
///
/// This value is descriptive only and grants no authorization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct GraphqlRootSetEntityExposure {
    /// Entity type name as declared in the root set.
    pub entity_name: &'static str,
    /// Whether generated public mutations for this entity are exposed.
    pub mutations_exposed: bool,
    /// Whether generated public subscriptions for this entity are exposed.
    pub subscriptions_exposed: bool,
}

impl GraphqlRootSetEntityExposure {
    /// Constructs a macro-generated entity exposure descriptor.
    #[doc(hidden)]
    pub const fn __generated(
        entity_name: &'static str,
        mutations_exposed: bool,
        subscriptions_exposed: bool,
    ) -> Self {
        Self {
            entity_name,
            mutations_exposed,
            subscriptions_exposed,
        }
    }
}

/// Static descriptive metadata for one named root set in a
/// [`compose_schema_roots!`](crate::compose_schema_roots) schema.
///
/// Descriptors are informative only: they do not enter any operation,
/// semantic, resolver, client, or interpretation fingerprint, and they grant
/// no resolver, field, row, or database authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct GraphqlRootSetDescriptor {
    /// Root-set label (matching the generated submodule name).
    pub label: &'static str,
    /// Canonical backend dialect name (`"sqlite"`, `"postgres"`, or `"mssql"`).
    pub backend: &'static str,
    /// Declared runtime schema ownership policy for this root set.
    pub schema_policy: SchemaPolicy,
    /// Effective generated exposure for each entity in this root set.
    pub entities: &'static [GraphqlRootSetEntityExposure],
    /// Source label declared for this root set (`source_label: "..."`), if
    /// any. The set's database handle must carry the same
    /// [`Database::source_label`](crate::db::Database::source_label).
    pub source_label: Option<&'static str>,
}

impl GraphqlRootSetDescriptor {
    /// Constructs a macro-generated root-set descriptor.
    #[doc(hidden)]
    pub const fn __generated(
        label: &'static str,
        backend: &'static str,
        schema_policy: SchemaPolicy,
        entities: &'static [GraphqlRootSetEntityExposure],
    ) -> Self {
        Self {
            label,
            backend,
            schema_policy,
            entities,
            source_label: None,
        }
    }

    /// Records a macro-generated root set's declared source label.
    #[doc(hidden)]
    #[must_use]
    pub const fn __with_source_label(mut self, source_label: &'static str) -> Self {
        self.source_label = Some(source_label);
        self
    }
}

/// Marker trait implemented by each per-set `RootSet` type emitted by
/// [`compose_schema_roots!`](crate::compose_schema_roots).
///
/// This trait is implemented only by macro-generated code. It associates a
/// composed root set with its backend marker, label, declared
/// [`SchemaPolicy`], and static [`GraphqlRootSetDescriptor`].
pub trait GraphqlRootSet: Send + Sync + 'static {
    /// Backend marker type for the database handle serving this root set.
    type Backend: OrmBackend;
    /// Root-set label (matching the generated submodule name).
    const LABEL: &'static str;
    /// Declared schema ownership policy for this root set.
    const SCHEMA_POLICY: SchemaPolicy;
    /// Static descriptive metadata for this root set.
    const DESCRIPTOR: &'static GraphqlRootSetDescriptor;
    /// Source label declared for this root set, if any. Required, and
    /// distinct, for every root set whose backend another root set shares.
    const SOURCE_LABEL: Option<&'static str> = None;
}

/// The database handle serving root set `R`, registered in the schema data
/// of every [`compose_schema_roots!`](crate::compose_schema_roots) schema.
///
/// Handwritten resolvers use [`request_root_set_database`] to reach the
/// handle of a named root set. The type is distinct for every root set, so
/// two root sets on one backend can never be confused with each other.
pub struct RootSetDatabase<R: GraphqlRootSet> {
    database: std::sync::Arc<crate::db::Database<R::Backend>>,
}

impl<R: GraphqlRootSet> RootSetDatabase<R> {
    /// Wraps a macro-generated root set's handle.
    #[doc(hidden)]
    pub fn __generated(database: std::sync::Arc<crate::db::Database<R::Backend>>) -> Self {
        Self { database }
    }

    /// The handle serving root set `R`.
    pub fn database(&self) -> &crate::db::Database<R::Backend> {
        &self.database
    }
}

/// The database handle serving root set `R` in the request's composed
/// schema.
///
/// # Errors
///
/// Returns an `INTERNAL_ERROR` GraphQL error when the schema was not built by
/// `R`'s composed schema builder.
pub fn request_root_set_database<'ctx, R: GraphqlRootSet>(
    ctx: &async_graphql::Context<'ctx>,
) -> async_graphql::Result<&'ctx crate::db::Database<R::Backend>> {
    ctx.data_opt::<RootSetDatabase<R>>()
        .map(RootSetDatabase::database)
        .ok_or_else(|| {
            crate::graphql::errors::graphql_internal_error(format!(
                "graphql-orm: root set `{}` has no database in this schema",
                R::LABEL
            ))
        })
}

/// Build-time validation error returned by composed schema builders generated
/// by [`compose_schema_roots!`](crate::compose_schema_roots).
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RootSetCompositionError {
    /// Operation catalogue composition failed (for example, a repeated entity
    /// identity across root sets).
    OperationCatalog(GraphqlOperationCatalogError),
    /// Semantic catalogue composition or validation failed.
    SemanticCatalog(GraphqlSemanticError),
    /// Two distinct Rust types claim the same public GraphQL type name across
    /// the composed schema.
    DuplicateGraphqlTypeName {
        /// Conflicting public GraphQL type name.
        graphql_type_name: String,
        /// Fully qualified Rust type name of the first claimant.
        first_rust_type: &'static str,
        /// Fully qualified Rust type name of the second claimant.
        second_rust_type: &'static str,
    },
    /// An entity declares a relation whose target is outside the owner's root
    /// set.
    CrossRootSetRelation {
        /// Label of the root set containing the owning entity.
        owner_set: &'static str,
        /// Entity name owning the relation field.
        owner_entity: String,
        /// GraphQL field name of the relation.
        field_name: &'static str,
        /// Declared target entity name.
        target_entity: String,
        /// Label of the root set containing the target entity, when present in
        /// another root set of the composition.
        target_set: Option<&'static str>,
    },
    /// A root set's runtime [`Database`](crate::db::Database) handle was
    /// configured with a [`SchemaPolicy`] different from the root set's
    /// declared policy.
    DatabasePolicyMismatch {
        /// Root-set label.
        set: &'static str,
        /// Policy declared in `compose_schema_roots!`.
        expected: SchemaPolicy,
        /// Policy configured on the supplied database handle.
        actual: SchemaPolicy,
    },
    /// A root set's database handle applies a different maximum page limit than
    /// the schema's declared `GRAPHQL_ORM_MAX_PAGE_LIMIT`.
    PageMaximumMismatch {
        /// Root-set label.
        set: &'static str,
        /// Schema-wide declared maximum page limit.
        declared: u32,
        /// Maximum page limit configured on the database handle (`None` means
        /// unbounded).
        configured: Option<i64>,
    },
    /// A root set's database row policy contradicts an exposed generated Keyset
    /// root.
    KeysetReadPolicy {
        /// Root-set label.
        set: &'static str,
        /// Underlying Keyset read-policy validation error.
        error: KeysetReadPolicyError,
    },
    /// Two root sets' database handles disagree on whether uncoded callback
    /// error messages are exposed.
    UncodedCallbackPolicyMismatch {
        /// Label of the first root set.
        first_set: &'static str,
        /// Whether the first handle exposes uncoded callback messages.
        first_enabled: bool,
        /// Label of the disagreeing root set.
        second_set: &'static str,
        /// Whether the disagreeing handle exposes uncoded callback messages.
        second_enabled: bool,
    },
    /// Two root sets' database handles install different scope matching:
    /// exact on one and a host matcher on the other, or two different host
    /// matchers. A composed schema serves one scope matching.
    ScopeMatchingMismatch {
        /// Label of the first root set.
        first_set: &'static str,
        /// Label of the disagreeing root set.
        second_set: &'static str,
    },
    /// A root set declares a source label, but its database handle carries
    /// none.
    SourceLabelMissing {
        /// Root-set label.
        set: &'static str,
        /// Source label declared for the root set.
        expected: &'static str,
    },
    /// A root set's database handle carries a source label other than the one
    /// the root set declares: the handle of another source.
    SourceLabelMismatch {
        /// Root-set label.
        set: &'static str,
        /// Source label declared for the root set.
        expected: &'static str,
        /// Source label carried by the supplied database handle.
        actual: String,
    },
    /// A root set on a backend shared with another root set was given a
    /// handle whose physical pool access mode contradicts the set's schema
    /// policy: a read-only set served by a pool opened for entity writes, or
    /// a writable set served by a read-only pool.
    DatabaseAccessModeMismatch {
        /// Root-set label.
        set: &'static str,
        /// Whether the root set's policy requires a pool opened for writes.
        expected_writable: bool,
        /// Whether the supplied handle's pool permits entity writes.
        actual_writable: bool,
    },
    /// Two root sets resolved to the same backend [`TypeId`] at build time.
    ///
    /// Composed schemas no longer return this: root sets may share a backend
    /// when each declares a distinct source label.
    DuplicateBackend {
        /// Label of the first root set.
        first_set: &'static str,
        /// Label of the duplicate root set.
        second_set: &'static str,
        /// Backend name.
        backend: &'static str,
    },
    /// A handwritten custom root exposes GraphQL fields omitted from its
    /// [`GraphqlRootFieldNames`](super::GraphqlRootFieldNames) declaration.
    UndeclaredHandwrittenRootFields {
        /// Rust type name of the handwritten root.
        owner: &'static str,
        /// Root fields exposed by the type but omitted from its declaration.
        undeclared_fields: Vec<String>,
    },
}

impl fmt::Display for RootSetCompositionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OperationCatalog(error) => {
                write!(f, "composed operation catalogue failed: {error}")
            }
            Self::SemanticCatalog(error) => {
                write!(f, "composed semantic catalogue failed: {error}")
            }
            Self::DuplicateGraphqlTypeName {
                graphql_type_name,
                first_rust_type,
                second_rust_type,
            } => write!(
                f,
                "duplicate GraphQL type name {graphql_type_name:?} across composed root sets: \
                 claimed by both {first_rust_type:?} and {second_rust_type:?}"
            ),
            Self::CrossRootSetRelation {
                owner_set,
                owner_entity,
                field_name,
                target_entity,
                target_set,
            } => match target_set {
                Some(target_set) => write!(
                    f,
                    "root set `{owner_set}` entity `{owner_entity}` field `{field_name}` targets \
                     `{target_entity}` in root set `{target_set}`; generated relations may only \
                     target entities in the same root set"
                ),
                None => write!(
                    f,
                    "root set `{owner_set}` entity `{owner_entity}` field `{field_name}` targets \
                     `{target_entity}`, which is not listed in root set `{owner_set}`; generated \
                     relations require their target entity in the same root set"
                ),
            },
            Self::DatabasePolicyMismatch {
                set,
                expected,
                actual,
            } => write!(
                f,
                "root set `{set}` requires database schema_policy {expected:?}, but the supplied \
                 Database is configured with {actual:?}"
            ),
            Self::PageMaximumMismatch {
                set,
                declared,
                configured,
            } => {
                let actual = match configured {
                    Some(maximum) => format!("a maximum page limit of {maximum}"),
                    None => "no maximum page limit".to_owned(),
                };
                write!(
                    f,
                    "root set `{set}`: this schema's maximum page limit is {declared} \
                     (`compose_schema_roots!(max_page_limit: ...)`, 100 when omitted), but the \
                     Database applies {actual}; configure it with \
                     `DatabaseBuilder::max_page_limit(Some({declared}))`"
                )
            }
            Self::KeysetReadPolicy { set, error } => {
                write!(
                    f,
                    "root set `{set}` keyset read-policy validation failed: {error}"
                )
            }
            Self::UncodedCallbackPolicyMismatch {
                first_set,
                first_enabled,
                second_set,
                second_enabled,
            } => write!(
                f,
                "composed root sets disagree on `exposes_uncoded_callback_messages`: root set \
                 `{first_set}` is {first_enabled} while root set `{second_set}` is \
                 {second_enabled}; all databases in a composed schema must agree"
            ),
            Self::ScopeMatchingMismatch {
                first_set,
                second_set,
            } => write!(
                f,
                "composed root sets disagree on `scope_matching`: root sets `{first_set}` and \
                 `{second_set}` install different scope matching; all databases in a composed \
                 schema must install the same `ScopeMatching` value"
            ),
            Self::SourceLabelMissing { set, expected } => write!(
                f,
                "root set `{set}` declares source_label {expected:?}, but the supplied Database \
                 carries no source label; label it with `Database::with_source_label` or \
                 `DatabaseBuilder::source_label`"
            ),
            Self::SourceLabelMismatch {
                set,
                expected,
                actual,
            } => write!(
                f,
                "root set `{set}` declares source_label {expected:?}, but the supplied Database \
                 is labelled {actual:?}; each root set must be given its own source's handle"
            ),
            Self::DatabaseAccessModeMismatch {
                set,
                expected_writable,
                actual_writable,
            } => {
                let describe = |writable: bool| {
                    if writable {
                        "a pool opened for entity writes"
                    } else {
                        "a read-only pool"
                    }
                };
                write!(
                    f,
                    "root set `{set}` requires {}, but the supplied Database uses {}",
                    describe(*expected_writable),
                    describe(*actual_writable),
                )
            }
            Self::DuplicateBackend {
                first_set,
                second_set,
                backend,
            } => write!(
                f,
                "root sets `{first_set}` and `{second_set}` both register backend {backend:?}; a \
                 composed schema can hold at most one Database per backend type"
            ),
            Self::UndeclaredHandwrittenRootFields {
                owner,
                undeclared_fields,
            } => write!(
                f,
                "graphql-orm: `{owner}` exposes root field(s) `{}` that its \
                 `GraphqlRootFieldNames` implementation does not declare, so \
                 `compose_schema_roots!` could not check them against generated operations",
                undeclared_fields.join("`, `"),
            ),
        }
    }
}

impl Error for RootSetCompositionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::OperationCatalog(error) => Some(error),
            Self::SemanticCatalog(error) => Some(error),
            Self::KeysetReadPolicy { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// Verifies that a [`Database`](crate::db::Database) handle's configured
/// [`SchemaPolicy`] matches the policy declared for root set `R`.
///
/// Called automatically by the builders generated by
/// [`compose_schema_roots!`](crate::compose_schema_roots), and available for
/// host startup validation.
///
/// # Errors
///
/// Returns [`RootSetCompositionError::DatabasePolicyMismatch`] when the
/// database handle's configured [`SchemaPolicy`] differs from
/// `R::SCHEMA_POLICY`.
pub fn admit_root_set_database<R: GraphqlRootSet>(
    database: &crate::db::Database<R::Backend>,
) -> Result<(), RootSetCompositionError> {
    let actual = database.schema_policy();
    if actual != R::SCHEMA_POLICY {
        return Err(RootSetCompositionError::DatabasePolicyMismatch {
            set: R::LABEL,
            expected: R::SCHEMA_POLICY,
            actual,
        });
    }
    Ok(())
}

/// Verifies that a [`Database`](crate::db::Database) handle is the one
/// declared for root set `R`.
///
/// When `R` declares a source label, the handle must carry the same label.
/// When `shares_backend` is set, because another root set of the composition
/// uses the same backend, the physical access mode of a read-only-by-default
/// backend's pool must also match `R`'s schema policy: only an
/// `external_writable` set may be served by a pool opened for entity writes.
///
/// Called automatically by the builders generated by
/// [`compose_schema_roots!`](crate::compose_schema_roots), and available for
/// host startup validation.
///
/// # Errors
///
/// Returns [`RootSetCompositionError::SourceLabelMissing`],
/// [`RootSetCompositionError::SourceLabelMismatch`] or
/// [`RootSetCompositionError::DatabaseAccessModeMismatch`].
pub fn admit_root_set_source<R: GraphqlRootSet>(
    database: &crate::db::Database<R::Backend>,
    shares_backend: bool,
) -> Result<(), RootSetCompositionError> {
    if let Some(expected) = R::SOURCE_LABEL {
        match database.source_label() {
            None => {
                return Err(RootSetCompositionError::SourceLabelMissing {
                    set: R::LABEL,
                    expected,
                });
            }
            Some(actual) if actual != expected => {
                return Err(RootSetCompositionError::SourceLabelMismatch {
                    set: R::LABEL,
                    expected,
                    actual: actual.to_owned(),
                });
            }
            Some(_) => {}
        }
    }
    if shares_backend && <R::Backend as OrmBackend>::READ_ONLY {
        let expected_writable = R::SCHEMA_POLICY == SchemaPolicy::ExternalWritable;
        // A handle without a pool cannot serve a root set at all.
        let actual_writable = database
            .try_pool()
            .is_ok_and(<R::Backend as OrmBackend>::pool_permits_entity_writes);
        if actual_writable != expected_writable {
            return Err(RootSetCompositionError::DatabaseAccessModeMismatch {
                set: R::LABEL,
                expected_writable,
                actual_writable,
            });
        }
    }
    Ok(())
}

/// Non-panicking declared page-maximum admission check for a composed root set.
///
/// # Errors
///
/// Returns [`RootSetCompositionError::PageMaximumMismatch`] when the database
/// handle applies a different maximum page limit than `declared`.
#[doc(hidden)]
pub fn admit_root_set_page_maximum<B: OrmBackend>(
    set: &'static str,
    database: &crate::db::Database<B>,
    declared: Option<u32>,
) -> Result<(), RootSetCompositionError> {
    let Some(declared) = declared else {
        return Ok(());
    };
    let configured = database.pagination_config().max_limit;
    if configured != Some(i64::from(declared)) {
        return Err(RootSetCompositionError::PageMaximumMismatch {
            set,
            declared,
            configured,
        });
    }
    Ok(())
}

/// Validates a root set's database row policies against exposed Keyset roots,
/// tagging any failure with the root set label.
///
/// # Errors
///
/// Returns [`RootSetCompositionError::KeysetReadPolicy`] on contradiction.
#[doc(hidden)]
pub fn admit_root_set_keyset_read_policies<B: OrmBackend>(
    set: &'static str,
    database: &crate::db::Database<B>,
    operation_catalog: &super::GraphqlOperationCatalog,
    entities: &[&'static EntityMetadata],
) -> Result<(), RootSetCompositionError> {
    database
        .validate_keyset_read_policies(operation_catalog, entities)
        .map_err(|error| RootSetCompositionError::KeysetReadPolicy { set, error })
}

/// Verifies that every database handle in a composed schema agrees on
/// `exposes_uncoded_callback_messages()`, returning the agreed setting.
///
/// # Errors
///
/// Returns [`RootSetCompositionError::UncodedCallbackPolicyMismatch`] when any
/// two root sets disagree.
#[doc(hidden)]
pub fn admit_root_set_uncoded_callback_policy(
    sets: &[(&'static str, bool)],
) -> Result<bool, RootSetCompositionError> {
    let Some(&(first_set, first_enabled)) = sets.first() else {
        return Ok(false);
    };
    for &(second_set, second_enabled) in &sets[1..] {
        if second_enabled != first_enabled {
            return Err(RootSetCompositionError::UncodedCallbackPolicyMismatch {
                first_set,
                first_enabled,
                second_set,
                second_enabled,
            });
        }
    }
    Ok(first_enabled)
}

/// Verifies that every database handle in a composed schema installs the
/// same scope matching, returning it for the schema data.
///
/// # Errors
///
/// Returns [`RootSetCompositionError::ScopeMatchingMismatch`] when any two
/// root sets differ.
#[doc(hidden)]
pub fn admit_root_set_scope_matching(
    sets: &[(&'static str, &crate::graphql::auth::ScopeMatching)],
) -> Result<crate::graphql::auth::ScopeMatching, RootSetCompositionError> {
    let Some(&(first_set, first)) = sets.first() else {
        return Ok(crate::graphql::auth::ScopeMatching::exact());
    };
    for &(second_set, second) in &sets[1..] {
        if !first.is_same(second) {
            return Err(RootSetCompositionError::ScopeMatchingMismatch {
                first_set,
                second_set,
            });
        }
    }
    Ok(first.clone())
}

/// Defense-in-depth build-time check ensuring no two root sets register the
/// same backend marker [`TypeId`].
///
/// # Errors
///
/// Returns [`RootSetCompositionError::DuplicateBackend`] if two root sets have
/// identical backend [`TypeId`]s.
#[doc(hidden)]
pub fn check_distinct_root_set_backends(
    sets: &[(&'static str, &'static str, TypeId)],
) -> Result<(), RootSetCompositionError> {
    let mut seen: Vec<(&'static str, TypeId)> = Vec::with_capacity(sets.len());
    for &(label, backend, type_id) in sets {
        if let Some(&(first_set, _)) = seen.iter().find(|&&(_, existing)| existing == type_id) {
            return Err(RootSetCompositionError::DuplicateBackend {
                first_set,
                second_set: label,
                backend,
            });
        }
        seen.push((label, type_id));
    }
    Ok(())
}

/// One entity's GraphQL type-name registration input for build-time uniqueness
/// validation across composed root sets.
#[doc(hidden)]
pub struct RootSetTypeIdentity {
    /// Served GraphQL type name (`<T as async_graphql::OutputType>::type_name()`).
    pub graphql_type_name: String,
    /// Optional semantic entity name (`Entity::graphql_semantic_metadata()`).
    pub semantic_name: Option<String>,
    /// Rust [`TypeId`] of the entity type.
    pub type_id: TypeId,
    /// Diagnostic Rust type name (`std::any::type_name::<T>()`).
    pub rust_type: &'static str,
}

impl RootSetTypeIdentity {
    /// Captures GraphQL type-name provenance for generated entity `T`.
    pub fn of<T: super::Entity + async_graphql::OutputType + 'static>() -> Self {
        Self {
            graphql_type_name: <T as async_graphql::OutputType>::type_name().into_owned(),
            semantic_name: T::graphql_semantic_metadata().map(|meta| meta.entity_name.clone()),
            type_id: TypeId::of::<T>(),
            rust_type: std::any::type_name::<T>(),
        }
    }
}

/// Validates that no two distinct Rust types claim the same public GraphQL type
/// name across the composed schema (entities and custom semantic object types).
///
/// # Errors
///
/// Returns [`RootSetCompositionError::DuplicateGraphqlTypeName`] on conflict.
#[doc(hidden)]
pub fn validate_unique_graphql_type_names(
    entities: &[RootSetTypeIdentity],
    custom_sources: &[GraphqlSemanticEntitySource],
) -> Result<(), RootSetCompositionError> {
    #[derive(Clone, Copy)]
    enum OwnerIdentity {
        Entity(TypeId, &'static str),
        CustomTyped(&'static str),
        CustomLegacy,
    }

    impl OwnerIdentity {
        fn rust_type(self) -> &'static str {
            match self {
                Self::Entity(_, name) | Self::CustomTyped(name) => name,
                Self::CustomLegacy => "<custom>",
            }
        }

        fn is_same_type(self, other: Self) -> bool {
            match (self, other) {
                (Self::Entity(a, _), Self::Entity(b, _)) => a == b,
                (Self::Entity(_, a), Self::CustomTyped(b))
                | (Self::CustomTyped(a), Self::Entity(_, b))
                | (Self::CustomTyped(a), Self::CustomTyped(b)) => a == b,
                (Self::CustomLegacy, Self::CustomLegacy) => true,
                _ => false,
            }
        }
    }

    let mut owners: BTreeMap<String, OwnerIdentity> = BTreeMap::new();
    let mut claim = |graphql_type_name: &str, identity: OwnerIdentity| {
        if let Some(&existing) = owners.get(graphql_type_name) {
            if !existing.is_same_type(identity) {
                return Err(RootSetCompositionError::DuplicateGraphqlTypeName {
                    graphql_type_name: graphql_type_name.to_owned(),
                    first_rust_type: existing.rust_type(),
                    second_rust_type: identity.rust_type(),
                });
            }
        } else {
            owners.insert(graphql_type_name.to_owned(), identity);
        }
        Ok(())
    };

    for entity in entities {
        let identity = OwnerIdentity::Entity(entity.type_id, entity.rust_type);
        claim(&entity.graphql_type_name, identity)?;
        if let Some(semantic_name) = &entity.semantic_name
            && semantic_name != &entity.graphql_type_name
        {
            claim(semantic_name, identity)?;
        }
    }
    for source in custom_sources {
        let name = source.metadata().entity_name.as_str();
        let identity = match source.rust_type_name() {
            Some(rust_type) => OwnerIdentity::CustomTyped(rust_type),
            None => OwnerIdentity::CustomLegacy,
        };
        claim(name, identity)?;
    }
    Ok(())
}

/// Validates at build time that every relation declared by an entity in a
/// composed root set targets an entity within the same root set.
///
/// Any relation targeting an entity belonging to another root set is always
/// rejected. Any GraphQL-readable relation whose target is absent from the
/// owner's root set is also rejected (its `RelationLoader` is not registered).
///
/// # Errors
///
/// Returns [`RootSetCompositionError::CrossRootSetRelation`] if a relation
/// crosses root-set boundaries or targets an unmounted entity.
#[doc(hidden)]
pub fn validate_root_set_relations(
    sets: &[(&'static str, &[&'static EntityMetadata])],
) -> Result<(), RootSetCompositionError> {
    let mut owner_by_entity: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    let mut members_by_set: BTreeMap<&'static str, BTreeSet<&'static str>> = BTreeMap::new();
    for &(label, entities) in sets {
        let entry = members_by_set.entry(label).or_default();
        for entity in entities {
            entry.insert(entity.entity_name);
            owner_by_entity.insert(entity.entity_name, label);
        }
    }

    for &(owner_set, entities) in sets {
        let own_members = &members_by_set[owner_set];
        for entity in entities {
            for relation in entity.relations.iter() {
                let target = relation.target_type;
                if own_members.contains(target) {
                    continue;
                }
                let target_set = owner_by_entity.get(target).copied();
                if target_set.is_some() || relation.is_readable {
                    return Err(RootSetCompositionError::CrossRootSetRelation {
                        owner_set,
                        owner_entity: entity.entity_name.to_owned(),
                        field_name: relation.field_name,
                        target_entity: target.to_owned(),
                        target_set,
                    });
                }
            }
        }
    }
    Ok(())
}

/// Non-panicking check that a handwritten Query or Mutation root declares every
/// root field it exposes.
///
/// # Errors
///
/// Returns [`RootSetCompositionError::UndeclaredHandwrittenRootFields`] when
/// `T` exposes any root field missing from `declared`.
#[doc(hidden)]
pub fn check_declared_object_root_fields<T>(
    owner: &'static str,
    declared: &[&str],
) -> Result<(), RootSetCompositionError>
where
    T: async_graphql::OutputType,
{
    let mut registry = async_graphql::registry::Registry::default();
    T::create_type_info(&mut registry);
    let undeclared = undeclared_root_fields(&registry, &T::type_name(), declared);
    if !undeclared.is_empty() {
        return Err(RootSetCompositionError::UndeclaredHandwrittenRootFields {
            owner,
            undeclared_fields: undeclared,
        });
    }
    Ok(())
}

/// Non-panicking check that a handwritten Subscription root declares every
/// root field it exposes.
///
/// # Errors
///
/// Returns [`RootSetCompositionError::UndeclaredHandwrittenRootFields`] when
/// `T` exposes any root field missing from `declared`.
#[doc(hidden)]
pub fn check_declared_subscription_root_fields<T>(
    owner: &'static str,
    declared: &[&str],
) -> Result<(), RootSetCompositionError>
where
    T: async_graphql::SubscriptionType,
{
    let mut registry = async_graphql::registry::Registry::default();
    T::create_type_info(&mut registry);
    let undeclared = undeclared_root_fields(&registry, &T::type_name(), declared);
    if !undeclared.is_empty() {
        return Err(RootSetCompositionError::UndeclaredHandwrittenRootFields {
            owner,
            undeclared_fields: undeclared,
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Compile-time const checks invoked by `compose_schema_roots!`
// ---------------------------------------------------------------------------

const fn same_str(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}

const fn schema_policy_name(policy: SchemaPolicy) -> &'static str {
    match policy {
        SchemaPolicy::ExternalReadOnly => "external_read_only",
        SchemaPolicy::ExternalWritable => "external_writable",
        SchemaPolicy::ValidateOnly => "validate_only",
        SchemaPolicy::PlanOnly => "plan_only",
        SchemaPolicy::Managed => "managed",
    }
}

const fn same_schema_policy(left: SchemaPolicy, right: SchemaPolicy) -> bool {
    matches!(
        (left, right),
        (
            SchemaPolicy::ExternalReadOnly,
            SchemaPolicy::ExternalReadOnly
        ) | (
            SchemaPolicy::ExternalWritable,
            SchemaPolicy::ExternalWritable
        ) | (SchemaPolicy::ValidateOnly, SchemaPolicy::ValidateOnly)
            | (SchemaPolicy::PlanOnly, SchemaPolicy::PlanOnly)
            | (SchemaPolicy::Managed, SchemaPolicy::Managed)
    )
}

const CONST_MSG_CAP: usize = 640;

struct ConstMessage {
    bytes: [u8; CONST_MSG_CAP],
    len: usize,
}

impl ConstMessage {
    const fn new() -> Self {
        Self {
            bytes: [0; CONST_MSG_CAP],
            len: 0,
        }
    }

    const fn push(mut self, text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut idx = 0;
        while idx < bytes.len() && self.len < CONST_MSG_CAP {
            let width = match bytes[idx] {
                0x00..=0x7F => 1,
                0xC0..=0xDF => 2,
                0xE0..=0xEF => 3,
                _ => 4,
            };
            if self.len + width > CONST_MSG_CAP || idx + width > bytes.len() {
                break;
            }
            let mut off = 0;
            while off < width {
                self.bytes[self.len] = bytes[idx + off];
                self.len += 1;
                off += 1;
            }
            idx += width;
        }
        self
    }
}

macro_rules! const_fail {
    ($message:expr) => {{
        let message = $message;
        let (text, _) = message.bytes.split_at(message.len);
        match core::str::from_utf8(text) {
            Ok(text) => panic!("{}", text),
            Err(_) => panic!("compose_schema_roots!: invalid root-set composition"),
        }
    }};
}

/// Fail compilation when an entity's derived backend differs from the root
/// set's declared backend.
#[doc(hidden)]
pub const fn assert_root_set_entity_backend(
    set_label: &str,
    set_backend: &str,
    entity_name: &str,
    entity_backend: &str,
) {
    if !same_str(set_backend, entity_backend) {
        const_fail!(
            ConstMessage::new()
                .push("compose_schema_roots!: entity `")
                .push(entity_name)
                .push("` in root set `")
                .push(set_label)
                .push("` was derived for backend \"")
                .push(entity_backend)
                .push("\", but root set `")
                .push(set_label)
                .push("` declares backend \"")
                .push(set_backend)
                .push("\"")
        );
    }
}

/// Fail compilation when an entity's declared `schema_policy` is incompatible
/// with its root set's declared `schema_policy`.
///
/// An entity with an explicit `schema_policy` must match the set's policy
/// exactly. An entity with no declared `schema_policy` is admitted only into a
/// non-MSSQL set whose policy is `SchemaPolicy::Managed`; MSSQL root sets
/// require every entity to declare `schema_policy` explicitly.
#[doc(hidden)]
pub const fn assert_root_set_entity_schema_policy(
    set_label: &str,
    set_backend: &str,
    set_policy: SchemaPolicy,
    entity_name: &str,
    entity_policy: Option<SchemaPolicy>,
) {
    let set_policy_str = schema_policy_name(set_policy);
    match entity_policy {
        Some(declared) => {
            if !same_schema_policy(declared, set_policy) {
                const_fail!(
                    ConstMessage::new()
                        .push("compose_schema_roots!: entity `")
                        .push(entity_name)
                        .push("` declares schema_policy \"")
                        .push(schema_policy_name(declared))
                        .push("\", which does not match root set `")
                        .push(set_label)
                        .push("` schema_policy \"")
                        .push(set_policy_str)
                        .push("\"")
                );
            }
        }
        None => {
            if same_str(set_backend, "mssql") {
                const_fail!(
                    ConstMessage::new()
                        .push("compose_schema_roots!: entity `")
                        .push(entity_name)
                        .push("` in MSSQL root set `")
                        .push(set_label)
                        .push("` must explicitly declare `schema_policy = \"")
                        .push(set_policy_str)
                        .push("\"` on its `#[graphql_entity(...)]` attribute")
                );
            }
            if !same_schema_policy(set_policy, SchemaPolicy::Managed) {
                const_fail!(ConstMessage::new()
                    .push("compose_schema_roots!: entity `")
                    .push(entity_name)
                    .push("` has no declared `schema_policy` (defaults to \"managed\") and cannot be placed in root set `")
                    .push(set_label)
                    .push("` with schema_policy \"")
                    .push(set_policy_str)
                    .push("\"; declare `schema_policy = \"")
                    .push(set_policy_str)
                    .push("\"` explicitly on the entity"));
            }
        }
    }
}

/// Fail compilation when a read-only root set enables generated subscriptions
/// (`generated_subscriptions: "all"`) while containing an entity that does not
/// declare `changed_source = "companion"`.
#[doc(hidden)]
pub const fn assert_root_set_readonly_changed_source(
    set_label: &str,
    set_backend: &str,
    set_schema_policy: &str,
    entity_name: &str,
    trusted_changed_source: bool,
) {
    if !trusted_changed_source {
        const_fail!(
            ConstMessage::new()
                .push("compose_schema_roots!: root set `")
                .push(set_label)
                .push("` is read-only (")
                .push(set_backend)
                .push(" with schema_policy \"")
                .push(set_schema_policy)
                .push("\"); entity `")
                .push(entity_name)
                .push("` does not declare `changed_source = \"companion\"`. Set `generated_subscriptions: \"none\"` or mark every entity in the set with `changed_source = \"companion\"` (observed external Changed for read-only sets is tracked in #208)")
        );
    }
}

/// Fail compilation when a source entity's `changed_companions` target does not
/// share the same table name and primary-key columns in the same order.
#[doc(hidden)]
pub const fn assert_changed_companion_compatible(
    source_entity: &str,
    source_table: &str,
    source_primary_keys: &[&str],
    companion_entity: &str,
    companion_table: &str,
    companion_primary_keys: &[&str],
) {
    if !same_str(source_table, companion_table) {
        const_fail!(
            ConstMessage::new()
                .push("changed_companions: companion `")
                .push(companion_entity)
                .push("` maps table \"")
                .push(companion_table)
                .push("\", but source `")
                .push(source_entity)
                .push("` maps table \"")
                .push(source_table)
                .push("\"; companion projections must target the same table")
        );
    }
    if source_primary_keys.len() != companion_primary_keys.len() {
        const_fail!(
            ConstMessage::new()
                .push("changed_companions: companion `")
                .push(companion_entity)
                .push("` primary-key column count does not match source `")
                .push(source_entity)
                .push("`; companion projections must declare the same primary key")
        );
    }
    let mut idx = 0;
    while idx < source_primary_keys.len() {
        if !same_str(source_primary_keys[idx], companion_primary_keys[idx]) {
            const_fail!(
                ConstMessage::new()
                    .push("changed_companions: companion `")
                    .push(companion_entity)
                    .push("` primary-key column \"")
                    .push(companion_primary_keys[idx])
                    .push("\" does not match source `")
                    .push(source_entity)
                    .push("` primary-key column \"")
                    .push(source_primary_keys[idx])
                    .push("\"")
            );
        }
        idx += 1;
    }
}

/// Fail compilation when an entity declares a relation whose target entity
/// belongs to another root set in the same `compose_schema_roots!` invocation.
#[doc(hidden)]
pub const fn assert_no_cross_set_relation_targets(
    owner_set: &str,
    owner_entity: &str,
    relation_targets: &[(&str, &str)],
    other_sets: &[(&str, &[&str])],
) {
    let mut rel_idx = 0;
    while rel_idx < relation_targets.len() {
        let (field_name, target_entity) = relation_targets[rel_idx];
        let mut set_idx = 0;
        while set_idx < other_sets.len() {
            let (other_label, other_entities) = other_sets[set_idx];
            let mut ent_idx = 0;
            while ent_idx < other_entities.len() {
                if same_str(target_entity, other_entities[ent_idx]) {
                    const_fail!(ConstMessage::new()
                        .push("compose_schema_roots!: entity `")
                        .push(owner_entity)
                        .push("` in root set `")
                        .push(owner_set)
                        .push("` declares relation `")
                        .push(field_name)
                        .push("` targeting `")
                        .push(target_entity)
                        .push("` in root set `")
                        .push(other_label)
                        .push("`; generated relations may only target entities within the same root set"));
                }
                ent_idx += 1;
            }
            set_idx += 1;
        }
        rel_idx += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphql::orm::{
        DeletePolicy, EntityMetadata, RelationChangePropagation, RelationMetadata,
    };

    fn dummy_entity(
        name: &'static str,
        relations: Vec<RelationMetadata>,
    ) -> &'static EntityMetadata {
        Box::leak(Box::new(EntityMetadata {
            entity_name: name,
            table_name: name,
            plural_name: name,
            primary_key: "id",
            primary_keys: vec!["id"].into_boxed_slice(),
            schema_policy: None,
            default_sort: "id ASC",
            default_sort_terms: &[],
            backup_enabled: false,
            backup_export_order: None,
            backup_restore_order: None,
            read_policy: None,
            write_policy: None,
            append_only: false,
            retention_policy: None,
            check_constraints: Box::new([]),
            fields: Box::new([]),
            indexes: Box::new([]),
            composite_unique_indexes: Box::new([]),
            relations: relations.into_boxed_slice(),
            search: None,
        }))
    }

    fn dummy_relation(
        field_name: &'static str,
        target_type: &'static str,
        is_readable: bool,
    ) -> RelationMetadata {
        RelationMetadata {
            has_source_condition: false,
            has_target_condition: false,
            is_readable,
            field_name,
            target_type,
            source_column: "target_id",
            target_column: "id",
            source_columns: &["target_id"],
            target_columns: &["id"],
            key_visibility: &[crate::graphql::orm::RelationKeyVisibility::Public],
            is_multiple: false,
            emit_foreign_key: true,
            on_delete: DeletePolicy::Restrict,
            propagate_change: RelationChangePropagation::None,
            search_fields: None,
        }
    }

    #[test]
    fn composed_root_sets_must_share_one_scope_matching() {
        use crate::graphql::auth::{
            ScopeMatchError, ScopeMatchRequest, ScopeMatcher, ScopeMatching,
        };
        struct Never;
        impl ScopeMatcher for Never {
            fn matches(&self, _: ScopeMatchRequest<'_>) -> Result<bool, ScopeMatchError> {
                Ok(false)
            }
        }
        let exact = ScopeMatching::exact();
        let host = ScopeMatching::host_custom(Never);
        let other = ScopeMatching::host_custom(Never);
        assert!(admit_root_set_scope_matching(&[]).unwrap().is_same(&exact));
        assert!(
            admit_root_set_scope_matching(&[("first", &exact), ("second", &exact)])
                .unwrap()
                .is_same(&exact)
        );
        assert!(
            admit_root_set_scope_matching(&[("first", &host), ("second", &host.clone())])
                .unwrap()
                .is_same(&host)
        );
        for (first, second) in [(&exact, &host), (&host, &exact), (&host, &other)] {
            assert_eq!(
                admit_root_set_scope_matching(&[("first", first), ("second", second)]).unwrap_err(),
                RootSetCompositionError::ScopeMatchingMismatch {
                    first_set: "first",
                    second_set: "second",
                }
            );
        }
    }

    #[test]
    fn uncoded_callback_policy_requires_agreement() {
        assert_eq!(
            admit_root_set_uncoded_callback_policy(&[("erp", false), ("picker", false)]),
            Ok(false)
        );
        assert_eq!(
            admit_root_set_uncoded_callback_policy(&[("erp", true), ("picker", true)]),
            Ok(true)
        );
        assert_eq!(
            admit_root_set_uncoded_callback_policy(&[("erp", false), ("picker", true)]),
            Err(RootSetCompositionError::UncodedCallbackPolicyMismatch {
                first_set: "erp",
                first_enabled: false,
                second_set: "picker",
                second_enabled: true,
            })
        );
    }

    #[test]
    fn distinct_root_set_backends_rejects_duplicate_type_id() {
        assert_eq!(
            check_distinct_root_set_backends(&[
                ("a", "sqlite", TypeId::of::<u8>()),
                ("b", "mssql", TypeId::of::<u16>()),
            ]),
            Ok(())
        );
        assert_eq!(
            check_distinct_root_set_backends(&[
                ("a", "sqlite", TypeId::of::<u8>()),
                ("b", "sqlite", TypeId::of::<u8>()),
            ]),
            Err(RootSetCompositionError::DuplicateBackend {
                first_set: "a",
                second_set: "b",
                backend: "sqlite",
            })
        );
    }

    #[test]
    fn validate_unique_graphql_type_names_detects_cross_type_collision() {
        let a = RootSetTypeIdentity {
            graphql_type_name: "SharedItem".to_owned(),
            semantic_name: Some("ItemA".to_owned()),
            type_id: TypeId::of::<u8>(),
            rust_type: "erp::ItemA",
        };
        let b = RootSetTypeIdentity {
            graphql_type_name: "SharedItem".to_owned(),
            semantic_name: Some("ItemB".to_owned()),
            type_id: TypeId::of::<u16>(),
            rust_type: "picker::ItemB",
        };
        let err = validate_unique_graphql_type_names(&[a, b], &[]).unwrap_err();
        assert_eq!(
            err,
            RootSetCompositionError::DuplicateGraphqlTypeName {
                graphql_type_name: "SharedItem".to_owned(),
                first_rust_type: "erp::ItemA",
                second_rust_type: "picker::ItemB",
            }
        );
    }

    #[test]
    fn validate_root_set_relations_rejects_cross_set_and_unmounted_readable_targets() {
        let owner_cross = dummy_entity(
            "Order",
            vec![dummy_relation("option", "PickerOption", true)],
        );
        let other = dummy_entity("PickerOption", vec![]);
        let err = validate_root_set_relations(&[("erp", &[owner_cross]), ("picker", &[other])])
            .unwrap_err();
        assert_eq!(
            err,
            RootSetCompositionError::CrossRootSetRelation {
                owner_set: "erp",
                owner_entity: "Order".to_owned(),
                field_name: "option",
                target_entity: "PickerOption".to_owned(),
                target_set: Some("picker"),
            }
        );

        let owner_unmounted = dummy_entity(
            "OptionItem",
            vec![dummy_relation("group", "MissingGroup", true)],
        );
        let err = validate_root_set_relations(&[("picker", &[owner_unmounted])]).unwrap_err();
        assert_eq!(
            err,
            RootSetCompositionError::CrossRootSetRelation {
                owner_set: "picker",
                owner_entity: "OptionItem".to_owned(),
                field_name: "group",
                target_entity: "MissingGroup".to_owned(),
                target_set: None,
            }
        );

        // Non-readable DB-only FK to an unlisted same-DB entity is permitted.
        let owner_db_fk = dummy_entity(
            "OptionItem",
            vec![dummy_relation("internalRef", "RepoOnly", false)],
        );
        assert_eq!(
            validate_root_set_relations(&[("picker", &[owner_db_fk])]),
            Ok(())
        );
    }

    // Const checks succeed for valid inputs.
    const _: () = assert_root_set_entity_backend("erp", "mssql", "Customer", "mssql");
    const _: () = assert_root_set_entity_schema_policy(
        "erp",
        "mssql",
        SchemaPolicy::ExternalReadOnly,
        "Customer",
        Some(SchemaPolicy::ExternalReadOnly),
    );
    const _: () = assert_root_set_entity_schema_policy(
        "picker",
        "sqlite",
        SchemaPolicy::Managed,
        "PickerOption",
        None,
    );
    const _: () = assert_no_cross_set_relation_targets(
        "erp",
        "Order",
        &[("customer", "Customer")],
        &[("picker", &["PickerOption", "PickerFreshness"])],
    );
}
