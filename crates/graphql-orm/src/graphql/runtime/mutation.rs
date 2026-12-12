//! Checked dynamic mutation registration over the runtime mutation engine.
use super::*;
use crate::graphql::orm::*;
use async_graphql::dynamic::*;

/// Explicit opt-in; each enabled action uses a separate state-machine transaction.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RuntimeGraphqlMutationOptions {
    /// Generate `create<Object>` mutations, for collections that have creatable fields.
    /// Defaults to `true`.
    pub create: bool,
    /// Generate `update<Object>` mutations, for collections that have updatable fields.
    /// Defaults to `true`.
    pub update: bool,
    /// Generate `delete<Object>` mutations. Defaults to `true`.
    pub delete: bool,
    /// Bounds on the input, values and records a mutation handles.
    pub limits: RuntimeMutationLimits,
    /// Bounds only post-commit record authorization, not the transaction itself.
    pub output_authorization_timeout: std::time::Duration,
    /// Opt-in Cascade/SetNull dependents for generated deletes; see
    /// [`RuntimeMutationRequest::with_dependent_changes`]. `None` keeps refusing
    /// such deletes with `unsupported_cascade`.
    pub dependent_changes: Option<RuntimeDependentLimits>,
    /// Bound on target keys per link mutation, and on the visible links it may read.
    pub max_link_keys: usize,
    /// Bound on links one delete may remove per join relation side.
    pub max_delete_links: usize,
    /// Opt-in `links` argument of `create<Object>` and `update<Object>`, for collections with
    /// many-to-many relations when updates are enabled: link changes applied to the written row
    /// in the same transaction (`RuntimeMutationRequest::with_link_change`).
    pub links_in_writes: bool,
    /// Opt-in optional inputs for [actor-stamped](RuntimeField::auto_actor) fields in
    /// `Create<Object>Input` and `Update<Object>Input`, for hosts whose write
    /// authority assigns actors explicitly. A supplied value is still refused with
    /// `field_denied` unless the write grant permits actor assignment
    /// (`RuntimeWriteGrant::with_actor_assignment`). Off by default: the fields
    /// are not input.
    pub actor_inputs: bool,
}
impl Default for RuntimeGraphqlMutationOptions {
    fn default() -> Self {
        Self {
            create: true,
            update: true,
            delete: true,
            limits: Default::default(),
            output_authorization_timeout: std::time::Duration::from_secs(5),
            dependent_changes: None,
            max_link_keys: RUNTIME_DEFAULT_MAX_LINK_KEYS,
            max_delete_links: RUNTIME_DEFAULT_MAX_DELETE_LINKS,
            links_in_writes: false,
            actor_inputs: false,
        }
    }
}
pub(super) fn actions(module: &RuntimeGraphqlModule) -> Vec<(&'static str, RuntimeMutationAction)> {
    let Some(options) = &module.options.mutations else {
        return vec![];
    };
    [
        (options.create, "create", RuntimeMutationAction::Create),
        (options.update, "update", RuntimeMutationAction::Update),
        (options.delete, "delete", RuntimeMutationAction::Delete),
    ]
    .into_iter()
    .filter_map(|(enabled, prefix, action)| enabled.then_some((prefix, action)))
    .collect()
}
/// Whether `f` is a generated input field: client-writable, or an actor stamp
/// when the module opted in to actor inputs.
fn is_input(module: &RuntimeGraphqlModule, f: &RuntimeField) -> bool {
    f.is_client_writable()
        || (f.auto_actor.is_some()
            && module
                .options
                .mutations
                .as_ref()
                .is_some_and(|o| o.actor_inputs))
}
/// Fields of `Create<Object>Input`.
pub(super) fn create_inputs<'a>(
    module: &'a RuntimeGraphqlModule,
    c: &'a RuntimeCollection,
) -> impl Iterator<Item = &'a RuntimeField> + 'a {
    c.fields.iter().filter(|f| {
        is_input(module, f)
            && !c
                .node_identity
                .as_ref()
                .is_some_and(|node| node.version_field == f.id)
    })
}
/// Fields of `Update<Object>Input`: non-key inputs.
pub(super) fn update_inputs<'a>(
    module: &'a RuntimeGraphqlModule,
    c: &'a RuntimeCollection,
) -> impl Iterator<Item = &'a RuntimeField> + 'a {
    c.fields.iter().filter(|f| {
        is_input(module, f)
            && !c.primary_key.contains(&f.id)
            && !c
                .node_identity
                .as_ref()
                .is_some_and(|node| node.version_field == f.id)
    })
}
/// Whether `create<Object>` takes an `input`: some field is client-writable (or an
/// actor stamp with `actor_inputs`).
pub(super) fn has_create_input(module: &RuntimeGraphqlModule, c: &RuntimeCollection) -> bool {
    create_inputs(module, c).next().is_some()
}
/// Whether `update<Object>` exists: some non-key field is client-writable (or an
/// actor stamp with `actor_inputs`).
pub(super) fn has_update_input(module: &RuntimeGraphqlModule, c: &RuntimeCollection) -> bool {
    update_inputs(module, c).next().is_some()
}
/// One generated mutation root of a collection.
pub(super) struct Root<'a> {
    pub name: String,
    pub action: RuntimeMutationAction,
    /// The join relation of a link mutation.
    pub link: Option<&'a RuntimeRelation>,
}
/// Generated mutation roots of one collection: enabled row actions, then one
/// `update<Object><Relation>Links` per many-to-many relation when updates are enabled.
/// A collection without client-writable non-key fields has no `update<Object>`.
pub(super) fn roots<'a>(module: &RuntimeGraphqlModule, c: &'a RuntimeCollection) -> Vec<Root<'a>> {
    let object = module.object_name(c);
    let mut roots = actions(module)
        .into_iter()
        .filter(|(_, action)| {
            *action != RuntimeMutationAction::Update || has_update_input(module, c)
        })
        .map(|(prefix, action)| Root {
            name: format!("{prefix}{object}"),
            action,
            link: None,
        })
        .collect::<Vec<_>>();
    if module.options.mutations.as_ref().is_some_and(|o| o.update) {
        for relation in c.relations.iter().filter(|r| r.join.is_some()) {
            roots.push(Root {
                name: format!("update{object}{}Links", pascal(&relation.api_name)),
                action: RuntimeMutationAction::Update,
                link: Some(relation),
            });
        }
    }
    roots
}
/// Whether `create<Object>`/`update<Object>` of `c` take a `links` argument.
pub(super) fn write_links(module: &RuntimeGraphqlModule, c: &RuntimeCollection) -> bool {
    module
        .options
        .mutations
        .as_ref()
        .is_some_and(|o| o.links_in_writes && o.update)
        && c.relations.iter().any(|r| r.join.is_some())
}
fn pascal(name: &str) -> String {
    let mut chars = name.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect::<String>())
        .unwrap_or_default()
}
pub(super) fn type_names(module: &RuntimeGraphqlModule, c: &RuntimeCollection) -> Vec<String> {
    let name = module.object_name(c);
    let Some(options) = &module.options.mutations else {
        return vec![];
    };
    let mut names = vec![format!("{name}MutationPayload")];
    if options.create && has_create_input(module, c) {
        names.push(format!("Create{name}Input"));
    }
    if options.update && has_update_input(module, c) {
        names.push(format!("Update{name}Input"));
    }
    if options.update || options.delete {
        names.push(format!("{name}KeyInput"));
    }
    if write_links(module, c) {
        names.push(format!("{name}LinksInput"));
        for relation in c.relations.iter().filter(|r| r.join.is_some()) {
            names.push(format!(
                "{name}{}LinkChangeInput",
                pascal(&relation.api_name)
            ));
        }
    }
    names
}
pub(super) fn types(module: &RuntimeGraphqlModule) -> Result<Vec<Type>, RuntimeGraphqlError> {
    let Some(options) = &module.options.mutations else {
        return Ok(vec![]);
    };
    let mut types = vec![];
    for c in &module.schema.schema().collections {
        let name = module.object_name(c);
        types.push(
            Object::new(format!("{name}MutationPayload"))
                .description(format!("Result of one {name} mutation"))
                .field(
                    super::schema::output("record", TypeRef::named(&name))
                        .description("The authorized record, when the mutation returns one"),
                )
                .into(),
        );
        // Without client-writable fields `create<Object>` takes no input and
        // `update<Object>` is omitted (GraphQL has no empty input objects).
        if options.create && has_create_input(module, c) {
            let mut input = InputObject::new(format!("Create{name}Input"))
                .description(format!("Values of a new {name} record"));
            for f in create_inputs(module, c) {
                let required =
                    !f.nullable && (f.default.is_none() || c.primary_key.contains(&f.id));
                input = input.field(
                    InputValue::new(
                        &f.api_name,
                        if required {
                            TypeRef::named_nn(super::scalar::name(f.value_kind))
                        } else {
                            TypeRef::named(super::scalar::name(f.value_kind))
                        },
                    )
                    .description(f.effective_description()),
                );
            }
            types.push(input.into());
        }
        if options.update && has_update_input(module, c) {
            let mut input = InputObject::new(format!("Update{name}Input")).description(format!(
                "Changed values of one {name} record; omitted fields are unchanged"
            ));
            for f in update_inputs(module, c) {
                input = input.field(
                    InputValue::new(
                        &f.api_name,
                        TypeRef::named(super::scalar::name(f.value_kind)),
                    )
                    .description(f.effective_description()),
                );
            }
            types.push(input.into());
        }
        if options.update || options.delete {
            let mut input = InputObject::new(format!("{name}KeyInput"))
                .description(format!("Primary key of one {name} record"));
            for id in &c.primary_key {
                let f = c
                    .fields
                    .iter()
                    .find(|f| &f.id == id)
                    .ok_or_else(|| RuntimeGraphqlError::new("invalid_composition"))?;
                input = input.field(
                    InputValue::new(
                        &f.api_name,
                        TypeRef::named_nn(if c.live_subscriptions.is_some() {
                            super::live::key_scalar(module, f.value_kind)
                        } else {
                            super::scalar::name(f.value_kind)
                        }),
                    )
                    .description(f.effective_description()),
                );
            }
            types.push(input.into());
        }
        if write_links(module, c) {
            let mut links = InputObject::new(format!("{name}LinksInput")).description(format!(
                "Link changes applied to the written {name} record in the same transaction"
            ));
            for relation in c.relations.iter().filter(|r| r.join.is_some()) {
                let target = module
                    .schema
                    .schema()
                    .collections
                    .iter()
                    .find(|t| t.id == relation.target)
                    .ok_or_else(|| RuntimeGraphqlError::new("invalid_composition"))?;
                let target = module.object_name(target);
                let change = format!("{name}{}LinkChangeInput", pascal(&relation.api_name));
                let keys = || TypeRef::named_nn_list(format!("{target}KeyInput"));
                types.push(
                    InputObject::new(&change)
                        .description(format!(
                            "Replace (`set`) or change (`add`, `remove`) the {} links",
                            relation.api_name
                        ))
                        .field(InputValue::new("set", keys()).description("Set"))
                        .field(InputValue::new("add", keys()).description("Add"))
                        .field(InputValue::new("remove", keys()).description("Remove"))
                        .into(),
                );
                links = links.field(
                    InputValue::new(&relation.api_name, TypeRef::named(&change))
                        .description(relation.effective_description()),
                );
            }
            types.push(links.into());
        }
    }
    Ok(types)
}

use crate::db::Database;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
pub(super) type FieldFactory = Box<
    dyn Fn(RuntimeGraphqlModule) -> Result<Vec<(String, Field)>, RuntimeGraphqlError> + Send + Sync,
>;

impl<B: RuntimeMutationBackend> RuntimeGraphqlRequest<B> {
    /// Attach the host-verified mutation environment (the physical dependency
    /// certificate for the pinned schema). A mutation request without one is refused
    /// with `authorization_missing`.
    pub fn with_mutation_environment(
        mut self,
        environment: Arc<RuntimeMutationEnvironment>,
    ) -> Self {
        self.mutation_environment = Some(environment);
        self
    }
    /// Attach the host's write authority, which must approve every write. There is no
    /// default; a mutation request without one is refused with `authorization_missing`.
    pub fn with_write_authority(mut self, authority: Arc<dyn RuntimeWriteAuthority<B>>) -> Self {
        self.write_authority = Some(Arc::new(authority));
        self
    }
    /// Attach an optional hook that runs in the mutation's transaction before commit.
    pub fn with_mutation_hook(mut self, hook: Arc<dyn RuntimeMutationHook<B>>) -> Self {
        self.mutation_hook = Some(Arc::new(hook));
        self
    }
}
impl<B: RuntimeMutationBackend> RuntimeGraphqlComposer<B> {
    /// Start the mutation root type called `name`. Fails with `unsupported_backend` if
    /// the backend cannot run runtime mutations, and with `name_collision` if a
    /// mutation root is already set or `name` is invalid or already registered.
    pub fn mutation_root(mut self, name: impl Into<String>) -> Result<Self, RuntimeGraphqlError> {
        let name = name.into();
        if !B::RUNTIME_MUTATIONS_SUPPORTED {
            return Err(RuntimeGraphqlError::new("unsupported_backend"));
        }
        if self.mutation.is_some()
            || !super::module::valid_name(&name, true)
            || !self.names.insert(name.clone())
        {
            return Err(RuntimeGraphqlError::new("name_collision"));
        }
        self.mutation = Some(Object::new(&name));
        self.mutation_name = Some(name);
        let database = self.database.clone();
        self.mutation_fields = Some(Box::new(move |module| fields(database.clone(), module)));
        Ok(self)
    }
    /// Add a host-authored mutation root field. The mutation root must have been
    /// started with [`Self::mutation_root`], otherwise this fails with
    /// `invalid_composition`. Fails with `name_collision` if the field's name is
    /// invalid or already used by another mutation root.
    pub fn mutation_field(mut self, field: RuntimeHostField) -> Result<Self, RuntimeGraphqlError> {
        let (name, field, semantic) =
            field.into_parts(GraphqlOperationKind::Mutation, self.limits.scalars)?;
        if !super::module::valid_name(&name, false) || !self.mutation_roots.insert(name.clone()) {
            return Err(RuntimeGraphqlError::new("name_collision"));
        }
        self.host_roots
            .insert((GraphqlOperationKind::Mutation, name));
        self.mutation = Some(
            self.mutation
                .take()
                .ok_or_else(|| RuntimeGraphqlError::new("invalid_composition"))?
                .field(field),
        );
        self.semantic.root(semantic);
        Ok(self)
    }
}
fn fields<B: RuntimeMutationBackend>(
    database: Database<B>,
    module: RuntimeGraphqlModule,
) -> Result<Vec<(String, Field)>, RuntimeGraphqlError> {
    let mut fields = vec![];
    for c in &module.schema.schema().collections {
        let object = module.object_name(c);
        for Root { name, action, link } in roots(&module, c) {
            if !super::module::valid_name(&name, false) {
                return Err(RuntimeGraphqlError::new("name_collision"));
            }
            let database = database.clone();
            let root = name.clone();
            let field = Field::new(
                &name,
                TypeRef::named_nn(format!("{object}MutationPayload")),
                move |ctx| {
                    let database = database.clone();
                    let root = root.clone();
                    FieldFuture::new(async move {
                        // Step-up precedes the write attempt and its cached outcome.
                        crate::graphql::assurance::enforce_operation_assurance(
                            ctx.ctx,
                            GraphqlOperationKind::Mutation,
                            &root,
                        )?;
                        execute(database, ctx).await.map(Some)
                    })
                },
            )
            .description(match link {
                Some(relation) => super::semantic::link_description(&object, &relation.api_name),
                None => super::semantic::mutation_description(action, &object),
            });
            let arguments = match link {
                Some(relation) => super::semantic::link_arguments(
                    &object,
                    &module.object_name(
                        module
                            .schema
                            .schema()
                            .collections
                            .iter()
                            .find(|t| t.id == relation.target)
                            .ok_or_else(|| RuntimeGraphqlError::new("invalid_composition"))?,
                    ),
                ),
                None => super::semantic::mutation_arguments(
                    action,
                    &object,
                    has_create_input(&module, c),
                    write_links(&module, c),
                ),
            };
            let field = arguments.into_iter().fold(field, |field, (name, ty)| {
                field.argument(
                    InputValue::new(name, super::schema::type_ref(&ty))
                        .description(super::semantic::argument_description(name)),
                )
            });
            fields.push((name, field));
        }
    }
    Ok(fields)
}

use super::plan::{Planner, invalid};
use async_graphql::{Value, parser::types::SelectionSet};
#[derive(Clone)]
pub(super) struct Prepared {
    node_id: bool,
    record_version: bool,
    module: RuntimeGraphqlModule,
    collection: RuntimeCollectionHandle,
    request: RuntimeMutationRequest,
    returning: Option<RuntimeProjection>,
    visibility: Option<RuntimePredicate>,
    limits: RuntimeGraphqlLimits,
    shape: super::execution::OutputShape,
    projected: Vec<super::projection::ProjectedPlan>,
    /// Stored fields the client selected; `returning` may add relation keys.
    selected: Vec<RuntimeFieldHandle>,
    /// Authorized to-one relation layers read after commit.
    children: Vec<super::plan::Plan>,
    protection: Option<super::execution::Protection>,
    /// Crypto and projection calls of payload relation reads, shared by every
    /// mutation field of one request.
    relation_budget: Arc<super::execution::PayloadBudget>,
    response_bytes: Arc<std::sync::atomic::AtomicUsize>,
    // Shared by occurrences of this response key, fresh for every execution.
    outcome: Arc<Mutex<GroupOutcome>>,
}

enum GroupOutcome {
    Ready,
    Running,
    Finished(async_graphql::Result<Value>),
}
enum GroupStart {
    Cached(async_graphql::Result<Value>),
    Execute(GroupExecution),
}
/// Owns the only execution attempt. Dropping an unfinished future is terminal too.
struct GroupExecution {
    outcome: Arc<Mutex<GroupOutcome>>,
    committed: bool,
    finished: bool,
}
impl GroupExecution {
    fn start(outcome: &Arc<Mutex<GroupOutcome>>) -> async_graphql::Result<GroupStart> {
        let mut state = outcome.lock().map_err(|_| uncertain_error())?;
        match &*state {
            GroupOutcome::Finished(result) => Ok(GroupStart::Cached(result.clone())),
            // The locked executor is serial at mutation roots. Fail closed if a host
            // extension reenters an in-progress resolver; never start a second attempt.
            GroupOutcome::Running => Ok(GroupStart::Cached(Err(uncertain_error()))),
            GroupOutcome::Ready => {
                *state = GroupOutcome::Running;
                Ok(GroupStart::Execute(Self {
                    outcome: outcome.clone(),
                    committed: false,
                    finished: false,
                }))
            }
        }
    }
    fn finish(&mut self, result: &async_graphql::Result<Value>) {
        if let Ok(mut state) = self.outcome.lock() {
            *state = GroupOutcome::Finished(result.clone());
        }
        self.finished = true;
    }
}
impl Drop for GroupExecution {
    fn drop(&mut self) {
        if !self.finished {
            let error = if self.committed {
                committed_error("mutation_payload_canceled")
            } else {
                // Cancellation may occur during COMMIT. Do not promise rollback or
                // invite automatic retries when the outcome cannot be confirmed.
                uncertain_error()
            };
            if let Ok(mut state) = self.outcome.lock() {
                *state = GroupOutcome::Finished(Err(error));
            }
        }
    }
}
fn uncertain_error() -> async_graphql::Error {
    use async_graphql::ErrorExtensions;
    wire_error("mutation_outcome_unknown").extend_with(|_, extensions| {
        extensions.set(
            "outcome",
            crate::graphql::errors::MutationOutcome::Unknown.as_str(),
        );
        extensions.set("retryable", false);
    })
}
fn mutation_error(error: RuntimeMutationError) -> RuntimeGraphqlError {
    RuntimeGraphqlError::new(error.code().as_str())
}
fn record_error(_: RuntimeRecordError) -> RuntimeGraphqlError {
    RuntimeGraphqlError::new("invalid_graphql_input")
}
/// One link change from `set`, or from `add` and `remove`, of `relation`'s target keys.
fn link_change<'v>(
    module: &RuntimeGraphqlModule,
    relation: &RuntimeRelationHandle,
    get: &dyn Fn(&str) -> Option<&'v Value>,
    limits: RuntimeGraphqlLimits,
    max_link_keys: usize,
) -> Result<RuntimeLinkChange, RuntimeGraphqlError> {
    let target = module
        .schema
        .schema()
        .collections
        .iter()
        .find(|t| &t.id == relation.target().id())
        .ok_or_else(invalid)?;
    let keys = |name: &str| -> Result<Option<Vec<RuntimeKey>>, RuntimeGraphqlError> {
        let Some(value) = get(name).filter(|v| **v != Value::Null) else {
            return Ok(None);
        };
        let Value::List(items) = value else {
            return Err(invalid());
        };
        if items.len() > max_link_keys {
            return Err(RuntimeGraphqlError::new("cost_exceeded"));
        }
        items
            .iter()
            .map(|item| {
                let fields = input_fields(module, target, relation.target(), item, limits)?;
                module
                    .schema
                    .runtime_key(relation.target(), &fields)
                    .map_err(mutation_error)
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    };
    match (keys("set")?, keys("add")?, keys("remove")?) {
        (Some(set), None, None) => Ok(RuntimeLinkChange::Replace(set)),
        (None, add, remove) if add.is_some() || remove.is_some() => Ok(RuntimeLinkChange::Delta {
            add: add.unwrap_or_default(),
            remove: remove.unwrap_or_default(),
        }),
        _ => Err(invalid()),
    }
}
fn input_fields(
    module: &RuntimeGraphqlModule,
    c: &RuntimeCollection,
    collection: &RuntimeCollectionHandle,
    input: &Value,
    limits: RuntimeGraphqlLimits,
) -> Result<Vec<(RuntimeFieldHandle, RuntimeValue)>, RuntimeGraphqlError> {
    let Value::Object(values) = input else {
        return Err(invalid());
    };
    values
        .iter()
        .map(|(name, value)| {
            let field = c
                .fields
                .iter()
                .find(|f| f.api_name == name.as_str())
                .ok_or_else(invalid)?;
            let handle = module
                .schema
                .resolve_field(collection, &field.id)
                .map_err(record_error)?;
            let value = if value == &Value::Null {
                RuntimeValue::Null
            } else if c.live_subscriptions.is_some() && c.primary_key.contains(&field.id) {
                super::live::decode_key_value(module, field.value_kind, value, limits.scalars)?
            } else {
                super::scalar::decode(field.value_kind, value, limits.scalars)?
            };
            Ok((handle, value))
        })
        .collect()
}
#[allow(clippy::too_many_arguments)]
pub(super) async fn prepare<B: RuntimeReadBackend>(
    modules: &[RuntimeGraphqlModule],
    context: Option<&RuntimeGraphqlRequest<B>>,
    mut row_security: super::execution::RowSecurity<'_, B>,
    protection: Option<&super::execution::Protection>,
    planner: &mut Planner<'_>,
    selections: &SelectionSet,
    root: &str,
    registry: &async_graphql::registry::Registry,
    mut denied: super::execution::Denials,
    check_query_root: impl Fn(&str) -> async_graphql::Result<()> + Send + Sync,
) -> Result<super::execution::Results, RuntimeGraphqlError> {
    let mut prepared = BTreeMap::new();
    let mut projection_calls = 0usize;
    let response_bytes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let relation_budget = Arc::new(super::execution::PayloadBudget::default());
    'fields: for field in planner.selections(selections, root, 0)? {
        // A root refused by the assurance pre-pass gets no host read authorization.
        if denied.contains_key(field.response_key().node.as_str()) {
            continue;
        }
        for module in modules {
            for c in &module.schema.schema().collections {
                for Root { name, action, link } in roots(module, c) {
                    let object = module.object_name(c);
                    if field.name.node.as_str() != name {
                        continue;
                    }
                    let context =
                        context.ok_or_else(|| RuntimeGraphqlError::new("authorization_missing"))?;
                    if context.write_authority.is_none() || context.mutation_environment.is_none() {
                        return Err(RuntimeGraphqlError::new("authorization_missing"));
                    }
                    let args = planner.resolve(&field)?;
                    if context.fingerprint != module.schema.fingerprint()
                        || args.get("expectedSchema")
                            != Some(&Value::String(module.schema.fingerprint().to_string()))
                    {
                        return Err(RuntimeGraphqlError::new("schema_mismatch"));
                    }
                    let collection = module
                        .schema
                        .resolve_collection(&c.id)
                        .map_err(record_error)?;
                    let mut fields = vec![];
                    let mut selected_fields = vec![];
                    let mut node_id = false;
                    let mut record_version = false;
                    let mut children = vec![];
                    let mut projected = vec![];
                    for payload in planner.selections(
                        &field.selection_set.node,
                        &format!("{object}MutationPayload"),
                        1,
                    )? {
                        if payload.name.node == "__typename" {
                            continue;
                        }
                        if payload.name.node != "record" {
                            return Err(invalid());
                        }
                        for selected in
                            planner.selections(&payload.selection_set.node, &object, 2)?
                        {
                            if selected.name.node == "__typename" {
                                continue;
                            }
                            if let Some(identity) = &c.node_identity {
                                let ids = if selected.name.node == "NodeId" {
                                    node_id = true;
                                    c.primary_key.clone()
                                } else if selected.name.node == "RecordVersion" {
                                    record_version = true;
                                    vec![identity.version_field.clone()]
                                } else {
                                    Vec::new()
                                };
                                if !ids.is_empty() {
                                    for id in ids {
                                        let handle = module
                                            .schema
                                            .resolve_field(&collection, &id)
                                            .map_err(record_error)?;
                                        if !fields.contains(&handle) {
                                            fields.push(handle.clone());
                                        }
                                        if !selected_fields.contains(&handle) {
                                            selected_fields.push(handle);
                                        }
                                    }
                                    continue;
                                }
                            }
                            // Relations are read after commit through the same nested
                            // layer authorization, batching and bounds as queries: a
                            // to-one object, or a to-many or join relation's page.
                            if let Some(r) = c
                                .relations
                                .iter()
                                .find(|r| r.api_name == selected.name.node.as_str())
                            {
                                let relation = module
                                    .schema
                                    .resolve_relation(&collection, &r.id)
                                    .map_err(record_error)?;
                                let target = module
                                    .schema
                                    .schema()
                                    .collections
                                    .iter()
                                    .find(|t| t.id == r.target)
                                    .ok_or_else(invalid)?;
                                // Parent identity and source keys (key-pair sources, or
                                // the join's source fields) anchor the related read.
                                for id in &c.primary_key {
                                    let handle = module
                                        .schema
                                        .resolve_field(&collection, id)
                                        .map_err(record_error)?;
                                    if !fields.contains(&handle) {
                                        fields.push(handle);
                                    }
                                }
                                for handle in relation.source_key_fields() {
                                    if !fields.contains(&handle) {
                                        fields.push(handle);
                                    }
                                }
                                children.push(planner.collection(
                                    module,
                                    target,
                                    &selected,
                                    Some(relation),
                                    1,
                                    3,
                                )?);
                                continue;
                            }
                            let f = c
                                .fields
                                .iter()
                                .find(|f| f.api_name == selected.name.node.as_str())
                                .ok_or_else(|| {
                                    RuntimeGraphqlError::new("unsupported_capability")
                                })?;
                            let handle = module
                                .schema
                                .resolve_field(&collection, &f.id)
                                .map_err(record_error)?;
                            if let Some(binding) = module.projection(&f.id) {
                                let names = planner.projected_selection(binding, &selected, 3)?;
                                super::projection::merge_projected(
                                    &mut projected,
                                    handle.clone(),
                                    &f.api_name,
                                    binding,
                                    names,
                                );
                            }
                            if !selected_fields.contains(&handle) {
                                selected_fields.push(handle.clone());
                            }
                            if !fields.contains(&handle) {
                                fields.push(handle);
                            }
                        }
                    }
                    for child in &children {
                        if let Err(error) = child.enforce_target_assurance(&check_query_root, true)
                        {
                            denied.insert(field.response_key().node.to_string(), error);
                            continue 'fields;
                        }
                    }
                    // Admission can read the database. Finish payload assurance first.
                    row_security
                        .admit(module, context.mutation_environment.as_deref())
                        .await?;
                    projection_calls = projection_calls
                        .checked_add(projected.len())
                        .ok_or_else(invalid)?;
                    if projection_calls > planner.limits.projection.max_calls {
                        return Err(RuntimeGraphqlError::new("cost_exceeded"));
                    }
                    let mut intent = super::plan::FilterIntent::default();
                    let expected = args
                        .get("expected")
                        .filter(|v| **v != Value::Null)
                        .map(|value| {
                            // Relation predicates are not admitted in CAS conditions.
                            super::plan::filter(
                                &module.schema,
                                &collection,
                                value,
                                planner.limits,
                                &mut intent,
                                &mut super::plan::RelationGrants::Disallowed,
                            )
                        })
                        .transpose()?;
                    let order = module
                        .schema
                        .runtime_order(&collection, None, planner.limits.query)
                        .map_err(super::plan::query_error)?;
                    let grant = if fields.is_empty() && expected.is_none() {
                        RuntimeReadGrant::new(None)
                    } else {
                        context
                            .authority
                            .authorize(RuntimeReadCheck {
                                schema: &module.schema,
                                collection: &collection,
                                projection: &fields,
                                filter: expected.as_ref(),
                                filter_operations: intent
                                    .operations
                                    .iter()
                                    .map(|(f, op)| (f, *op))
                                    .collect(),
                                requested_order: &[],
                                order_was_supplied: false,
                                order: &order,
                                logical_operators: intent.logical,
                                relation: None,
                                include_count: false,
                                projections: projected
                                    .iter()
                                    .map(super::projection::ProjectedPlan::selection)
                                    .collect(),
                                relation_filters: Vec::new(),
                                purpose: RuntimeReadPurpose::Select,
                                operation_purpose: RuntimeReadPurpose::Select,
                                search: None,
                            })
                            .await?
                    };
                    // Nested layers are authorized like query layers, before any write.
                    for child in &mut children {
                        super::execution::authorize(child, context, protection, planner.limits)
                            .await?;
                    }
                    let returning = if fields.is_empty() {
                        None
                    } else {
                        Some(
                            module
                                .schema
                                .resolve_projection(&collection, &fields)
                                .map_err(record_error)?,
                        )
                    };
                    let options = module.options.mutations.as_ref().ok_or_else(invalid)?;
                    let mut limits = options.limits;
                    macro_rules! restrict {
                        ($($field:ident),* $(,)?) => {
                            $(limits.query.$field = limits.query.$field.min(planner.limits.query.$field);)*
                        }
                    }
                    restrict!(
                        max_predicate_depth,
                        max_predicate_nodes,
                        max_values_per_list,
                        max_bind_parameters,
                        max_order_terms,
                        max_projection_fields,
                        default_page_size,
                        max_page_size,
                        max_cursor_bytes,
                        max_cursor_values
                    );
                    limits.max_record_bytes = limits
                        .max_record_bytes
                        .min(planner.limits.max_response_bytes);
                    let input = args
                        .get("input")
                        .map(|v| input_fields(module, c, &collection, v, planner.limits))
                        .transpose()?
                        .unwrap_or_default();
                    let max_link_keys = options.max_link_keys;
                    let max_delete_links = options.max_delete_links;
                    let request = if let Some(relation) = link {
                        let relation = module
                            .schema
                            .resolve_relation(&collection, &relation.id)
                            .map_err(record_error)?;
                        let change = link_change(
                            module,
                            &relation,
                            &|name: &str| args.get(name),
                            planner.limits,
                            max_link_keys,
                        )?;
                        let source_keys = input_fields(
                            module,
                            c,
                            &collection,
                            args.get("key").ok_or_else(invalid)?,
                            planner.limits,
                        )?;
                        let key = module
                            .schema
                            .runtime_key(&collection, &source_keys)
                            .map_err(mutation_error)?;
                        module.schema.runtime_link_request(
                            &relation,
                            key,
                            change,
                            returning.clone(),
                            max_link_keys,
                            limits,
                        )
                    } else if action == RuntimeMutationAction::Create {
                        module.schema.runtime_create_request(
                            &collection,
                            &input,
                            returning.clone(),
                            limits,
                        )
                    } else {
                        let keys = input_fields(
                            module,
                            c,
                            &collection,
                            args.get("key").ok_or_else(invalid)?,
                            planner.limits,
                        )?;
                        let key = module
                            .schema
                            .runtime_key(&collection, &keys)
                            .map_err(mutation_error)?;
                        if action == RuntimeMutationAction::Update {
                            module.schema.runtime_update_request(
                                key,
                                &input,
                                expected,
                                returning.clone(),
                                limits,
                            )
                        } else {
                            module
                                .schema
                                .runtime_delete_request(key, expected, returning.clone(), limits)
                                .and_then(|request| match options.dependent_changes {
                                    Some(dependents) => request.with_dependent_changes(dependents),
                                    None => Ok(request),
                                })
                                .map(|request| request.with_max_delete_links(max_delete_links))
                        }
                    }
                    .map_err(mutation_error)?;
                    // Opt-in link changes of a create or update, one per named relation.
                    let request = match args.get("links").filter(|v| **v != Value::Null) {
                        Some(links) if link.is_none() && write_links(module, c) => {
                            let Value::Object(changes) = links else {
                                return Err(invalid());
                            };
                            let mut request = request;
                            for (name, change) in changes {
                                let relation = c
                                    .relations
                                    .iter()
                                    .find(|r| r.join.is_some() && r.api_name == name.as_str())
                                    .ok_or_else(invalid)?;
                                let relation = module
                                    .schema
                                    .resolve_relation(&collection, &relation.id)
                                    .map_err(record_error)?;
                                let Value::Object(parts) = change else {
                                    return Err(invalid());
                                };
                                let change = link_change(
                                    module,
                                    &relation,
                                    &|part: &str| parts.get(part),
                                    planner.limits,
                                    max_link_keys,
                                )?;
                                request = request
                                    .with_link_change(&relation, change, max_link_keys)
                                    .map_err(mutation_error)?;
                            }
                            request
                        }
                        Some(_) => return Err(invalid()),
                        None => request,
                    };
                    // Reserve B's preimage, DML and result reads, excluding host hook I/O, for
                    // every write and for each attached link change, which runs as its own link
                    // mutation of the written row.
                    let writes = prepared
                        .values()
                        .map(|p: &Prepared| &p.request)
                        .chain(std::iter::once(&request))
                        .map(|r| r.attached_link_changes().count().saturating_add(1))
                        .fold(0usize, usize::saturating_add);
                    if writes.saturating_mul(4) > planner.limits.max_statements
                        || prepared.len().saturating_add(1) > planner.limits.max_materialized_nodes
                    {
                        return Err(RuntimeGraphqlError::new("cost_exceeded"));
                    }
                    let shape = super::execution::OutputShape::compile(
                        planner,
                        registry,
                        &field.selection_set.node,
                        &format!("{object}MutationPayload"),
                        0,
                    )?;
                    prepared.insert(
                        field.response_key().node.to_string(),
                        Prepared {
                            node_id,
                            record_version,
                            module: module.clone(),
                            collection,
                            request,
                            returning,
                            visibility: grant.predicate,
                            limits: planner.limits,
                            shape,
                            projected,
                            selected: selected_fields,
                            children,
                            protection: protection.cloned(),
                            relation_budget: relation_budget.clone(),
                            response_bytes: response_bytes.clone(),
                            outcome: Arc::new(Mutex::new(GroupOutcome::Ready)),
                        },
                    );
                }
            }
        }
    }
    Ok(super::execution::Results(BTreeMap::new(), prepared, denied))
}

struct AuthorityAdapter<B: RuntimeMutationBackend> {
    host: Arc<dyn RuntimeWriteAuthority<B>>,
    prepared: Prepared,
}
impl<B: RuntimeMutationBackend> RuntimeWriteAuthority<B> for AuthorityAdapter<B> {
    fn authorize_intent<'a>(
        &'a self,
        check: RuntimeWriteIntent<'a>,
        tx: &'a mut MutationContext<'_, B>,
    ) -> futures::future::BoxFuture<'a, Result<RuntimeWriteGrant, RuntimeMutationError>> {
        Box::pin(async move {
            let grant = self.host.authorize_intent(check, tx).await?;
            // Dependent rows of an opted-in delete belong to other rows or collections;
            // the host's write authority alone decides them.
            if check.cause().is_some() {
                return Ok(grant);
            }
            grant.graphql_restrict(
                &self.prepared.module.schema,
                &self.prepared.collection,
                self.prepared.visibility.clone(),
                self.prepared.limits.query,
            )
        })
    }
    fn authorize_preimage<'a>(
        &'a self,
        check: RuntimePreimageCheck<'a>,
        tx: &'a mut MutationContext<'_, B>,
    ) -> futures::future::BoxFuture<'a, Result<(), RuntimeMutationError>> {
        self.host.authorize_preimage(check, tx)
    }
    fn authorize_result<'a>(
        &'a self,
        check: RuntimeResultCheck<'a>,
        tx: &'a mut MutationContext<'_, B>,
    ) -> futures::future::BoxFuture<'a, Result<RuntimeReturnGrant, RuntimeMutationError>> {
        self.host.authorize_result(check, tx)
    }
    fn authorize_links<'a>(
        &'a self,
        check: RuntimeLinkCheck<'a>,
        tx: &'a mut MutationContext<'_, B>,
    ) -> futures::future::BoxFuture<'a, Result<(), RuntimeMutationError>> {
        self.host.authorize_links(check, tx)
    }
    fn link_target_visibility<'a>(
        &'a self,
        check: RuntimeLinkVisibilityCheck<'a>,
        tx: &'a mut MutationContext<'_, B>,
    ) -> futures::future::BoxFuture<'a, Result<Option<RuntimePredicate>, RuntimeMutationError>>
    {
        self.host.link_target_visibility(check, tx)
    }
}
fn wire_error(code: &'static str) -> async_graphql::Error {
    use async_graphql::ErrorExtensions;
    async_graphql::Error::new(code).extend_with(|_, extensions| extensions.set("code", code))
}
async fn execute<B: RuntimeMutationBackend>(
    database: Database<B>,
    ctx: ResolverContext<'_>,
) -> async_graphql::Result<FieldValue<'static>> {
    // Unprepared first: over `execute_stream` neither value is present, and the
    // refusal must not name an internal type.
    let results = super::execution::Results::prepared(&ctx)?;
    if ctx
        .data_opt::<crate::graphql::orm::DependentDeleteGuard>()
        .is_some()
    {
        // This runtime path does not yet provide a physical effect receipt.
        // Refuse before dispatch rather than detecting missing proof after writes.
        return Err(wire_error("unsupported_capability"));
    }
    let context = ctx
        .data_opt::<RuntimeGraphqlRequest<B>>()
        .ok_or_else(|| wire_error("authorization_missing"))?;
    let selection = ctx.field();
    let key = selection.alias().unwrap_or(selection.name());
    results.admit(key)?;
    let prepared = results
        .1
        .get(key)
        .ok_or_else(|| wire_error("authorization_missing"))?
        .clone();
    let mut execution = match GroupExecution::start(&prepared.outcome)? {
        GroupStart::Cached(result) => return result.map(super::schema::field_value),
        GroupStart::Execute(execution) => execution,
    };
    let result = execute_once(database, context, &prepared, key, &mut execution).await;
    execution.finish(&result);
    result.map(super::schema::field_value)
}
async fn execute_once<B: RuntimeMutationBackend>(
    database: Database<B>,
    context: &RuntimeGraphqlRequest<B>,
    prepared: &Prepared,
    key: &str,
    execution: &mut GroupExecution,
) -> async_graphql::Result<Value> {
    let environment = context
        .mutation_environment
        .clone()
        .ok_or_else(|| wire_error("authorization_missing"))?;
    let authority = context
        .write_authority
        .as_ref()
        .and_then(|a| a.downcast_ref::<Arc<dyn RuntimeWriteAuthority<B>>>())
        .ok_or_else(|| wire_error("authorization_missing"))?
        .clone();
    let hook = context
        .mutation_hook
        .as_ref()
        .map(|h| {
            h.downcast_ref::<Arc<dyn RuntimeMutationHook<B>>>()
                .cloned()
                .ok_or_else(|| wire_error("authorization_missing"))
        })
        .transpose()?;
    let request = prepared.request.clone();
    let adapter = AuthorityAdapter {
        host: authority,
        prepared: prepared.clone(),
    };
    let effect = database
        .transaction_with_auth(
            TransactionMode::StateMachine,
            context.auth.as_ref(),
            move |tx| {
                Box::pin(async move {
                    let effect = tx
                        .mutate_runtime(&environment, &request, &adapter)
                        .await
                        .map_err(crate::graphql::errors::OrmPublicError::from)?;
                    if let Some(hook) = hook {
                        tx.run_runtime_before_commit(hook.as_ref(), &effect)
                            .await
                            .map_err(crate::graphql::errors::OrmPublicError::from)?;
                    }
                    Ok(effect)
                })
            },
        )
        .await
        .map_err(|error| {
            let code = match error {
                TransactionError::Rejected(error) => {
                    error.runtime_mutation_code().unwrap_or("mutation_rejected")
                }
                TransactionError::Retryable(_) => "transaction_retryable",
                TransactionError::Failed(_) => "transaction_failed",
            };
            wire_error(code)
        })?;
    execution.committed = true;
    let Some(projection) = prepared.returning.as_ref() else {
        let payload = async_graphql::value!({"record":null});
        reserve_payload(prepared, &payload, key)?;
        return Ok(payload);
    };
    let record = effect
        .record()
        .ok_or_else(|| committed_error("mutation_payload_failed"))?;
    let kind = if effect.action() == RuntimeMutationAction::Delete {
        RuntimeMutationRecordKind::DeletedPreimage
    } else {
        RuntimeMutationRecordKind::CommittedResult
    };
    let timeout = prepared
        .module
        .options
        .mutations
        .as_ref()
        .ok_or_else(|| committed_error("mutation_payload_failed"))?
        .output_authorization_timeout;
    let decision = tokio::time::timeout(
        timeout,
        context
            .authority
            .release_mutation_result(RuntimeMutationOutputCheck {
                schema: &prepared.module.schema,
                collection: &prepared.collection,
                action: effect.action(),
                kind,
                projection,
                record,
                projections: prepared
                    .projected
                    .iter()
                    .map(super::projection::ProjectedPlan::selection)
                    .collect(),
            }),
    )
    .await;
    match decision {
        Ok(Ok(super::RuntimeMutationRelease::Release)) => {}
        // The host withholds a record the caller may not see; the mutation stays committed.
        Ok(Ok(super::RuntimeMutationRelease::Withhold)) => {
            let payload = async_graphql::value!({"record":null});
            reserve_payload(prepared, &payload, key)?;
            return Ok(payload);
        }
        Ok(Err(error)) if error == RuntimeGraphqlError::denied() => {
            return Err(committed_error("mutation_payload_denied"));
        }
        Ok(Err(_)) => return Err(committed_error("mutation_payload_failed")),
        Err(_) => return Err(committed_error("mutation_payload_timeout")),
    }
    // Serialize only the authorized selected projection, never internal policy/key fields.
    let metadata = prepared
        .module
        .schema
        .schema()
        .collections
        .iter()
        .find(|c| &c.id == prepared.collection.id())
        .ok_or_else(|| committed_error("mutation_payload_failed"))?;
    let pending = super::execution::PendingNode::new(
        &prepared.module,
        metadata,
        &prepared.collection,
        record,
        &prepared.selected,
        &prepared.projected,
        prepared.node_id,
        prepared.record_version,
    )
    .map_err(|_| committed_error("mutation_payload_failed"))?;
    // One accounting with the final reservation: what earlier roots used, this
    // root's key and the record with its ordinary fields, measured from the
    // stored values as `reserve_payload` will measure the whole payload, and
    // encoded only once that fits.
    let maximum = prepared.limits.max_response_bytes;
    let record_shapes = super::execution::Shapes::of(&prepared.shape).select("record");
    let (mut payload, spent) = encode_record(
        prepared
            .response_bytes
            .load(std::sync::atomic::Ordering::SeqCst),
        key,
        &prepared.shape,
        pending,
        maximum,
    )
    .map_err(|_| committed_error("mutation_payload_failed"))?;
    // Related records are read first, through each child's authorized layer,
    // continuing the same running total: their structure and ordinary fields
    // are reserved before any host object is copied into the payload.
    let related = super::execution::PayloadRelations::read(
        &database,
        context,
        prepared.protection.as_ref(),
        prepared.limits,
        &prepared.relation_budget,
        &prepared.module.schema,
        record,
        &prepared.children,
        record_shapes.clone(),
        spent,
    )
    .await
    .map_err(|_| committed_error("mutation_payload_failed"))?;
    // Host objects resolve only after commit and the independent release check,
    // each charged before the next and refused before it is copied.
    let mut items = Vec::with_capacity(prepared.projected.len());
    for projected in &prepared.projected {
        let stored = match record
            .state(&projected.field)
            .map_err(|_| committed_error("mutation_payload_failed"))?
        {
            RuntimeFieldState::Value(value) => value,
            RuntimeFieldState::Null => &RuntimeValue::Null,
            RuntimeFieldState::Unloaded => return Err(committed_error("mutation_payload_failed")),
        };
        items.push((projected, stored));
    }
    let (projected, charged) = project_committed(
        &items,
        &prepared.module.schema,
        super::RuntimeProjectionPurpose::MutationResult {
            action: effect.action(),
            kind,
        },
        context.auth.as_ref(),
        context.projection_context.as_deref(),
        prepared.limits,
        &record_shapes,
        maximum.saturating_sub(related.spent()),
    )
    .await
    .map_err(|_| committed_error("mutation_payload_failed"))?;
    // The related records' own projections come last.
    let related = related
        .finish(charged)
        .await
        .map_err(|_| committed_error("mutation_payload_failed"))?;
    let Value::Object(fields) = &mut payload else {
        return Err(committed_error("mutation_payload_failed"));
    };
    let Some(Value::Object(values)) = fields.get_mut("record") else {
        return Err(committed_error("mutation_payload_failed"));
    };
    for (name, value) in projected.into_iter().chain(related) {
        values.insert(async_graphql::Name::new(name), value);
    }
    reserve_payload(prepared, &payload, key)?;
    Ok(payload)
}

/// The immutable transaction-captured image presented after confirmed commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeMutationRecordKind {
    /// The row as the committed create or update wrote it, captured in the
    /// transaction.
    CommittedResult,
    /// The deleted row's authorized preimage; never a post-commit database reread.
    DeletedPreimage,
}
/// Independent release check. Unselected/internal fields remain unloaded.
pub struct RuntimeMutationOutputCheck<'a> {
    /// The validated runtime schema the mutation ran against.
    pub schema: &'a ValidatedRuntimeSchema,
    /// The collection that was written.
    pub collection: &'a RuntimeCollectionHandle,
    /// Whether the write was a create, an update or a delete.
    pub action: RuntimeMutationAction,
    /// Whether `record` is the committed result or the deleted preimage.
    pub kind: RuntimeMutationRecordKind,
    /// Fields the client selected from the payload's record.
    pub projection: &'a RuntimeProjection,
    /// The transaction-captured record to authorize for release.
    pub record: &'a RuntimeRecord,
    /// Projected fields whose host objects will be resolved after this release check.
    pub projections: Vec<super::RuntimeProjectedSelection<'a>>,
}
fn committed_error(code: &'static str) -> async_graphql::Error {
    use async_graphql::ErrorExtensions;
    wire_error(code).extend_with(|_, extensions| {
        extensions.set(
            "outcome",
            crate::graphql::errors::MutationOutcome::Committed.as_str(),
        );
        extensions.set("retryable", false);
    })
}

/// Bytes a mutation root adds before its payload: its response key, by the
/// rule of the response measure.
fn root_bytes(key: &str) -> usize {
    key.len().saturating_mul(6).saturating_add(8)
}

/// The payload `{ record }` of one committed record and the response budget
/// used once it is added: earlier mutation roots, this root's key and the
/// payload's present fields, measured as [`reserve_payload`] measures. The
/// record's stored values are measured before any is encoded; a total above
/// `maximum` is refused with `cost_exceeded` and encodes nothing.
fn encode_record(
    earlier: usize,
    key: &str,
    shape: &super::execution::OutputShape,
    pending: super::execution::PendingNode<'_>,
    maximum: usize,
) -> Result<(Value, usize), RuntimeGraphqlError> {
    let shapes = super::execution::Shapes::of(shape);
    // The payload object without its record, then each `record` key.
    let outer = spent_after(
        earlier,
        key,
        shape,
        &Value::Object(Default::default()),
        maximum,
    )?
    .checked_add(shapes.slot_bytes("record", false)?)
    .filter(|bytes| *bytes <= maximum)
    .ok_or_else(|| RuntimeGraphqlError::new("cost_exceeded"))?;
    let mut spent = outer;
    let record = pending.encode_within(&shapes.select("record"), maximum - outer, |bytes| {
        spent += bytes;
        Ok(())
    })?;
    let payload = Value::Object(
        [(async_graphql::Name::new("record"), record)]
            .into_iter()
            .collect(),
    );
    Ok((payload, spent))
}
fn spent_after(
    earlier: usize,
    key: &str,
    shape: &super::execution::OutputShape,
    payload: &Value,
    maximum: usize,
) -> Result<usize, RuntimeGraphqlError> {
    let mut bytes = earlier.saturating_add(root_bytes(key));
    if bytes > maximum {
        return Err(RuntimeGraphqlError::new("cost_exceeded"));
    }
    shape.measure_present(payload, &mut bytes, maximum)?;
    Ok(bytes)
}

/// Resolve each projected field of one committed record within `remaining`
/// response bytes, charged where `shapes` place it in the response by the rule
/// of the final measure. Each projection is charged before the next resolves,
/// and the one that exceeds the remainder is refused with `cost_exceeded`
/// before its object is copied into the payload. Returns the outputs and the
/// bytes charged.
#[allow(clippy::too_many_arguments)]
async fn project_committed(
    items: &[(&super::projection::ProjectedPlan, &RuntimeValue)],
    schema: &ValidatedRuntimeSchema,
    purpose: super::RuntimeProjectionPurpose,
    auth: Option<&DbAuthContext>,
    context: Option<&(dyn std::any::Any + Send + Sync)>,
    limits: RuntimeGraphqlLimits,
    shapes: &super::execution::Shapes<'_>,
    mut remaining: usize,
) -> Result<(Vec<(String, Value)>, usize), RuntimeGraphqlError> {
    let mut output = Vec::with_capacity(items.len());
    let mut charged = 0usize;
    for (projected, stored) in items {
        let maximum = limits.max_response_bytes;
        let charge = |value: &Value| shapes.field_bytes(&projected.api_name, value, maximum);
        let (mut values, bytes) = projected
            .resolve(
                schema,
                std::slice::from_ref(stored),
                purpose,
                auth,
                context,
                limits,
                remaining,
                &charge,
            )
            .await?;
        remaining = remaining
            .checked_sub(bytes)
            .ok_or_else(|| RuntimeGraphqlError::new("cost_exceeded"))?;
        charged = charged.saturating_add(bytes);
        let value = values
            .pop()
            .ok_or_else(|| RuntimeGraphqlError::new("projection_failed"))?;
        output.push((projected.api_name.clone(), value));
    }
    Ok((output, charged))
}

fn reserve_payload(prepared: &Prepared, payload: &Value, key: &str) -> async_graphql::Result<()> {
    use std::sync::atomic::Ordering;
    let maximum = prepared.limits.max_response_bytes;
    let mut bytes = root_bytes(key);
    prepared
        .shape
        .measure(payload, &mut bytes, maximum)
        .map_err(|_| committed_error("mutation_payload_failed"))?;
    prepared
        .response_bytes
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |used| {
            used.checked_add(bytes).filter(|total| *total <= maximum)
        })
        .map_err(|_| committed_error("mutation_payload_failed"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::execution::{OutputShape, PendingNode, Shapes};
    use super::super::projection::tests::{
        OBJECT_BYTES, fixture, materialized, record_shape, reset_materialized,
    };
    use super::*;

    fn purpose() -> super::super::RuntimeProjectionPurpose {
        super::super::RuntimeProjectionPurpose::MutationResult {
            action: RuntimeMutationAction::Update,
            kind: RuntimeMutationRecordKind::CommittedResult,
        }
    }

    /// `updateFile { record { label avatar { name } banner { name } } }`.
    fn payload_shape() -> OutputShape {
        let leaf = || OutputShape::of_fields(vec![]);
        let object = || OutputShape::of_fields(vec![("name", "name", leaf())]);
        OutputShape::of_fields(vec![(
            "record",
            "record",
            OutputShape::of_fields(vec![
                ("label", "label", leaf()),
                ("avatar", "avatar", object()),
                ("banner", "banner", object()),
            ]),
        )])
    }

    fn payload(label: &str) -> Value {
        async_graphql::value!({ "record": { "label": label } })
    }

    /// Projections of one committed record share the remaining budget: each is
    /// charged, as the final measure charges it, before the next resolves, and
    /// the one that exceeds the remainder is refused before it is copied (#528).
    #[tokio::test]
    async fn committed_projections_share_the_remaining_budget() {
        let (schema, plans) = fixture();
        let file = RuntimeValue::Uuid(uuid::Uuid::from_bytes([1; 16]));
        let items = plans.iter().map(|plan| (plan, &file)).collect::<Vec<_>>();
        let shape = record_shape();
        let shapes = Shapes::of(&shape);
        let run = |remaining: usize| {
            project_committed(
                &items,
                &schema,
                purpose(),
                None,
                None,
                Default::default(),
                &shapes,
                remaining,
            )
        };
        reset_materialized();
        let (both, charged) = run(2 * OBJECT_BYTES).await.unwrap();
        assert_eq!((both.len(), charged), (2, 2 * OBJECT_BYTES));
        assert_eq!(materialized(), 2);
        // The first resolves; the second needs more than what is left.
        reset_materialized();
        let refused = run(OBJECT_BYTES + OBJECT_BYTES / 2).await;
        assert_eq!(
            refused.err().map(RuntimeGraphqlError::code),
            Some("cost_exceeded")
        );
        assert_eq!(materialized(), 1);
    }

    /// Ordinary fields and earlier roots are charged with the final measure's
    /// rule before any projection resolves: 1,000 control characters take six
    /// bytes each once escaped, so a 6,500-byte budget leaves no room for a
    /// projected object, and nothing is copied. Counting raw string length
    /// would have left about 5,400 bytes (#528).
    #[tokio::test]
    async fn ordinary_fields_and_earlier_roots_use_the_final_measure() {
        let (schema, plans) = fixture();
        let shape = payload_shape();
        let record = Shapes::of(&shape).select("record");
        let file = RuntimeValue::Uuid(uuid::Uuid::from_bytes([1; 16]));
        let items = vec![(&plans[0], &file)];
        let control = "\u{1}".repeat(1_000);
        let maximum = 6_500;
        for (earlier, label) in [(0, control.as_str()), (maximum - 300, "short")] {
            let spent =
                spent_after(earlier, "updateFile", &shape, &payload(label), maximum).unwrap();
            let mut exact = 0;
            shape
                .measure_present(&payload(label), &mut exact, usize::MAX)
                .unwrap();
            assert_eq!(spent, earlier + root_bytes("updateFile") + exact);
            reset_materialized();
            let refused = project_committed(
                &items,
                &schema,
                purpose(),
                None,
                None,
                RuntimeGraphqlLimits {
                    max_response_bytes: maximum,
                    ..Default::default()
                },
                &record,
                maximum - spent,
            )
            .await;
            assert_eq!(
                refused.err().map(RuntimeGraphqlError::code),
                Some("cost_exceeded"),
                "{earlier} earlier bytes"
            );
            assert_eq!(materialized(), 0, "{earlier} earlier bytes");
        }
        // Earlier roots that already exceed the budget refuse before measuring.
        let late = PendingNode::of(vec![]);
        assert_eq!(
            encode_record(maximum, "updateFile", &shape, late, maximum)
                .err()
                .map(RuntimeGraphqlError::code),
            Some("cost_exceeded")
        );
        assert_eq!(
            spent_after(maximum, "updateFile", &shape, &payload("x"), maximum)
                .err()
                .map(RuntimeGraphqlError::code),
            Some("cost_exceeded")
        );
    }

    /// A committed record's ordinary fields are measured from their stored
    /// values before any is encoded: with earlier roots, this root's key and
    /// the payload structure, the total is what `reserve_payload` measures
    /// for the encoded payload, and one byte less encodes nothing (#528).
    #[test]
    fn committed_records_are_measured_before_their_fields_are_encoded() {
        // `updateFile { record { label alias: label } }`.
        let leaf = || OutputShape::of_fields(vec![]);
        let shape = OutputShape::of_fields(vec![(
            "record",
            "record",
            OutputShape::of_fields(vec![("label", "label", leaf()), ("alias", "label", leaf())]),
        )]);
        let large = [
            RuntimeValue::String("\u{1}".repeat(50_000)),
            RuntimeValue::Json(serde_json::json!(["\"".repeat(50_000)])),
            RuntimeValue::Bytes(vec![1; 100_000]),
        ];
        for value in &large {
            let pending = || PendingNode::of(vec![("label", value)]);
            let earlier = 300;
            super::super::scalar::tests::reset_encoded();
            let (payload, spent) =
                encode_record(earlier, "updateFile", &shape, pending(), usize::MAX).unwrap();
            assert_eq!(super::super::scalar::tests::encoded(), 1);
            let mut final_measure = 0;
            shape
                .measure(&payload, &mut final_measure, usize::MAX)
                .unwrap();
            assert_eq!(spent, earlier + root_bytes("updateFile") + final_measure);
            assert_eq!(
                spent,
                spent_after(earlier, "updateFile", &shape, &payload, usize::MAX).unwrap()
            );
            assert_eq!(
                encode_record(earlier, "updateFile", &shape, pending(), spent)
                    .unwrap()
                    .1,
                spent
            );
            for maximum in [spent - 1, 400] {
                super::super::scalar::tests::reset_encoded();
                assert_eq!(
                    encode_record(earlier, "updateFile", &shape, pending(), maximum)
                        .err()
                        .map(RuntimeGraphqlError::code),
                    Some("cost_exceeded")
                );
                assert_eq!(
                    super::super::scalar::tests::encoded(),
                    0,
                    "encoded before refusal at {maximum}"
                );
            }
        }
    }
}
