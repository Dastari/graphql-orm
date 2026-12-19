//! Authorization for explicit hidden-source edges. All joins and both policy
//! decisions run again for each subscriber, including after payload resolution.
use super::*;
use crate::graphql::orm::{
    DbAuthContext, EntityQuery, MutationContext, PageInput, PaginationConfig, PolicyView,
    ReadVisibility, RelationReadScope, WriteBackend,
};
use crate::graphql::subscriptions::{
    AdmittedParent, ChangedReplaySize, HiddenCheck, SubscriptionEventSource,
};

/// Generated, pair-specific proof. Only the indicated slots and the relation
/// itself may be used internally despite having no public subscription field.
#[doc(hidden)]
#[derive(Clone)]
pub struct HiddenSource<S> {
    pub marked: &'static [bool],
    pub relation_rust_name: &'static str,
    pub relation_policy: Option<&'static str>,
    pub tuple: fn(&S) -> crate::Result<Option<Vec<SqlValue>>>,
    pub condition: fn(&S) -> Option<SqlValue>,
    pub heap_bytes: fn(&S) -> usize,
}

const MAX_PRIVATE_BYTES: usize = 64 * 1024;

struct Proof<S, T> {
    edge: PropagationEdge,
    config: HiddenSource<S>,
    source_keys: fn(&S) -> Vec<SqlValue>,
    target_keys: fn(&T) -> Vec<SqlValue>,
    // Only the original delete can populate this slot. Rebind the entire
    // tuple from this same row instead of retaining a second copy of it.
    deleted: Option<Box<S>>,
}

struct Reader<'a, 'ctx, B: OrmBackend> {
    view: PolicyView<'a, B>,
    ctx: Option<&'a Context<'ctx>>,
    surface: EntityAccessSurface,
}

impl<B: WriteBackend> Reader<'_, '_, B> {
    async fn visibility<R: Entity + 'static>(
        &self,
        scope: Option<RelationReadScope>,
    ) -> Option<ReadVisibility> {
        let PolicyView { db, authority } = self.view;
        db.row_policy()?;
        db.entity_policy()?;
        db.field_policy()?;
        db.ensure_entity_access_as(
            authority,
            self.ctx,
            R::entity_name(),
            R::metadata().read_policy,
            EntityAccessKind::Read,
            self.surface,
        )
        .await
        .ok()?;
        match scope {
            Some(scope) => db
                .relation_read_visibility_as::<R>(authority, self.ctx, scope)
                .await
                .ok(),
            None => db
                .read_visibility_as::<R>(authority, self.ctx, self.surface)
                .await
                .ok(),
        }
    }

    async fn read<R: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static>(
        &self,
        tx: Option<&mut MutationContext<'_, B>>,
        query: EntityQuery<R, B>,
        visibility: &ReadVisibility,
    ) -> crate::Result<Option<R>> {
        let Ok(query) = query.with_read_visibility(visibility) else {
            return Ok(None);
        };
        let query = query.paginate(&PageInput {
            limit: Some(2),
            offset: Some(0),
        });
        let mut rows = match tx {
            Some(tx) => query.fetch_all_in_transaction(tx).await?,
            None => {
                let Some(ctx) = self.ctx else { return Ok(None) };
                query
                    .fetch_all_with_auth_and_pagination(
                        self.view.db,
                        ctx.data_opt::<DbAuthContext>(),
                        PaginationConfig::unbounded(),
                    )
                    .await?
            }
        };
        Ok(if rows.len() == 1 { rows.pop() } else { None })
    }

    async fn admit<R: Entity + Send + Sync + 'static>(
        &self,
        row: &R,
        mut fields: Vec<(&'static str, bool)>,
    ) -> Option<()> {
        let PolicyView { db, authority } = self.view;
        let name = R::entity_name();
        if !db
            .can_read_row_as(
                authority,
                self.ctx,
                name,
                R::metadata().read_policy,
                self.surface,
                row,
            )
            .await
            .ok()?
        {
            return None;
        }
        for key in R::PRIMARY_KEYS {
            let mut matches = R::columns()
                .iter()
                .filter(|c| c.name == *key || B::DIALECT.quote_identifier_path(c.name) == *key);
            fields.push((matches.next()?.api_name, false));
            if matches.next().is_some() {
                return None;
            }
        }
        for (field, internal) in fields {
            let (api, allowed, policy) = R::subscription_field_policy(field)?;
            if api != field || allowed == internal {
                return None;
            }
            if let Some(ctx) = self.ctx {
                db.ensure_readable_field(ctx, name, api, policy, Some(row))
                    .await
                    .ok()?;
            } else {
                db.ensure_repository_readable_field(None, name, api, policy, Some(row))
                    .await
                    .ok()?;
            }
        }
        Some(())
    }
}

impl<S, T> Proof<S, T> {
    fn bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(2 * size_of::<usize>())
            .saturating_add(self.deleted.as_deref().map_or(0, |row| {
                size_of::<S>().saturating_add((self.config.heap_bytes)(row))
            }))
    }

    // Pinned reads and release use the same predicates and policy gates.
    // SQL errors abort the write; admission failures suppress just this hop.
    async fn authorize<B: WriteBackend>(
        &self,
        reader: Reader<'_, '_, B>,
        mut tx: Option<&mut MutationContext<'_, B>>,
        keys: &[SqlValue],
        target_keys: &[SqlValue],
        deleted: Option<&S>,
    ) -> crate::Result<Option<T>>
    where
        S: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
        T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        let edge = &self.edge;
        let config = &self.config;
        if keys.is_empty()
            || keys.len() != S::PRIMARY_KEYS.len()
            || target_keys.is_empty()
            || target_keys.len() != T::PRIMARY_KEYS.len()
            || edge.fields.len() != config.marked.len()
            || !config.marked.contains(&true)
            || S::subscription_field_policy(edge.relation)
                != Some((edge.relation, false, config.relation_policy))
        {
            return Ok(None);
        }
        let scope = RelationReadScope::__for_target::<T>(
            S::entity_name(),
            S::metadata().read_policy,
            edge.relation,
            config.relation_rust_name,
            config.relation_policy,
            false,
            reader.surface,
        );
        let Some(source_visibility) = reader.visibility::<S>(None).await else {
            return Ok(None);
        };
        let Some(target_visibility) = reader.visibility::<T>(Some(scope)).await else {
            return Ok(None);
        };
        let mut source_fields = vec![(edge.relation, true)];
        let mut target_fields = Vec::new();
        let mut target = EntityQuery::<T, B>::new();
        let mut predicates = Vec::new();
        let mut binds = target_keys.to_vec();
        for key in T::PRIMARY_KEYS {
            let name = B::DIALECT.render_identifier_path(key);
            predicates.push(format!("__gom_propagation_target.{name} = ?"));
        }
        // Read by the full tuple and compare the witnessed PK below. A PK
        // restriction on this lookup would hide a second matching parent.
        let mut target_columns = Vec::new();
        for ((from, to), marked) in edge.fields.iter().zip(config.marked) {
            let Some(a) = find_source_column::<S>(from) else {
                return Ok(None);
            };
            let Some(b) = find_target_condition_column::<T, B>(to) else {
                return Ok(None);
            };
            let name = B::DIALECT.quote_identifier_path(b.name);
            predicates.push(format!(
                "__gom_propagation_target.{name} = {}.{}",
                B::DIALECT.render_table_identifier_path(S::TABLE_NAME),
                B::DIALECT.quote_identifier_path(a.name)
            ));
            source_fields.push((a.api_name, *marked));
            target_fields.push((b.api_name, false));
            target_columns.push(name);
        }
        if let Some(condition) = edge.target_condition {
            let Some(col) = find_target_condition_column::<T, B>(condition.member) else {
                return Ok(None);
            };
            if !condition.value.matches_logical_type(col.logical_type) {
                return Ok(None);
            }
            let name = B::DIALECT.quote_identifier_path(col.name);
            let value = condition.value.to_sql_value_for_column::<T, B>(col);
            predicates.push(format!("__gom_propagation_target.{name} = ?"));
            target = target.where_clause(&format!("{name} = ?"), value.clone());
            binds.push(value);
            target_fields.push((col.api_name, false));
        }
        let mut source = EntityQuery::<S, B>::new();
        for (key, value) in S::PRIMARY_KEYS.iter().zip(keys) {
            source = source.where_clause(
                &format!("{} = ?", B::DIALECT.render_identifier_path(key)),
                value.clone(),
            );
        }
        if let Some(condition) = edge.source_condition {
            let Some(col) = find_source_column::<S>(condition.member) else {
                return Ok(None);
            };
            if !condition.value.matches_logical_type(col.logical_type) {
                return Ok(None);
            }
            source_fields.push((col.api_name, false));
            source = source.where_clause(
                &format!("{} = ?", B::DIALECT.quote_identifier_path(col.name)),
                condition.value.to_sql_value_for_column::<S, B>(col),
            );
        }
        let current;
        let row = if let Some(row) = deleted {
            // Never consult a possibly reused primary key for a deletion.
            if !matches!(
                source_visibility,
                ReadVisibility::CallbackOnly | ReadVisibility::Unrestricted
            ) || !matches!(
                reader
                    .view
                    .db
                    .can_read_deleted_preimage(
                        reader.ctx,
                        S::entity_name(),
                        S::metadata().read_policy,
                        reader.surface,
                        row
                    )
                    .await,
                Ok(true)
            ) {
                return Ok(None);
            }
            row
        } else {
            source = source.where_values(
                &format!(
                    "EXISTS (SELECT 1 FROM {} AS __gom_propagation_target WHERE {})",
                    B::DIALECT.render_table_identifier_path(T::TABLE_NAME),
                    predicates.join(" AND ")
                ),
                binds,
            );
            let Some(row) = reader
                .read(tx.as_deref_mut(), source, &source_visibility)
                .await?
            else {
                return Ok(None);
            };
            current = row;
            &current
        };
        if (self.source_keys)(row) != keys
            || edge.source_condition.is_some_and(|c| {
                !(config.condition)(row).is_some_and(|v| c.value.matches_sql_value(&v))
            })
            || reader.admit(row, source_fields).await.is_none()
        {
            return Ok(None);
        }
        let Some(tuple) = (config.tuple)(row)? else {
            return Ok(None);
        };
        if tuple.len() != target_columns.len() {
            return Ok(None);
        }
        for (column, value) in target_columns.iter().zip(tuple) {
            target = target.where_clause(&format!("{column} = ?"), value);
        }
        let Some(parent) = reader.read(tx, target, &target_visibility).await? else {
            return Ok(None);
        };
        if (self.target_keys)(&parent) != target_keys
            || reader.admit(&parent, target_fields).await.is_none()
        {
            return Ok(None);
        }
        Ok(Some(parent))
    }
}

impl<S, T, B> HiddenCheck<B> for Proof<S, T>
where
    B: WriteBackend,
    S: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    fn retained_bytes(&self) -> usize {
        self.bytes()
    }
    fn target_authority(&self, ctx: &Context<'_>) -> Result<()> {
        (self.edge.target_authority)(ctx)
    }
    fn check<'a>(
        &'a self,
        db: &'a Database<B>,
        ctx: &'a Context<'_>,
        keys: &'a [SqlValue],
        target_keys: &'a [SqlValue],
    ) -> BoxFuture<'a, Result<AdmittedParent>> {
        Box::pin(async move {
            let reader = Reader {
                view: PolicyView::of(db),
                ctx: Some(ctx),
                surface: EntityAccessSurface::GraphqlSubscription,
            };
            let parent = self
                .authorize(reader, None, keys, target_keys, self.deleted.as_deref())
                .await
                .ok()
                .flatten()
                .ok_or_else(|| OrmPublicError::forbidden().into_graphql_error())?;
            Ok(Box::new(parent) as AdmittedParent)
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn witness<S, T, K, B>(
    tx: &mut MutationContext<'_, B>,
    ctx: Option<&Context<'_>>,
    edge: &PropagationEdge,
    config: &HiddenSource<S>,
    hooks: &PropagationHooks<S, T, K, B>,
    keys: &[SqlValue],
    target_keys: &[SqlValue],
    deleted: Option<&S>,
) -> crate::Result<Option<(SubscriptionEventSource<B>, T)>>
where
    B: WriteBackend,
    S: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    let handle = tx.__policy();
    // A nested repository call can inherit a hook request for its entity
    // and row checks only. Field and deleted-preimage callbacks cannot see
    // that authority, so this edge has no complete proof in that scope.
    if ctx.is_none() && handle.view().authority.hook_request().is_some() {
        return Ok(None);
    }
    let reader = Reader {
        view: handle.view(),
        ctx,
        surface: if ctx.is_some() {
            EntityAccessSurface::GraphqlMutation
        } else {
            EntityAccessSurface::Repository
        },
    };
    let mut proof = Proof {
        edge: *edge,
        config: config.clone(),
        source_keys: hooks.source_keys,
        target_keys: hooks.target_keys,
        deleted: None,
    };
    if deleted.is_some_and(|row| {
        proof
            .bytes()
            .saturating_add(size_of::<S>())
            .saturating_add((config.heap_bytes)(row))
            > MAX_PRIVATE_BYTES
    }) {
        return Ok(None);
    }
    let Some(parent) = proof
        .authorize(reader, Some(tx), keys, target_keys, deleted)
        .await?
    else {
        return Ok(None);
    };
    proof.deleted = deleted.cloned().map(Box::new);
    let mut source =
        SubscriptionEventSource::new::<S>(keys.to_vec(), edge.relation, "", edge.source_authority);
    // Include the private source identity as well as the boxed row. Charge
    // the clone's actual allocations, which can differ from the original.
    if deleted.is_some()
        && !fits_private_budget::<B>(proof.bytes(), &source.keys, source.id.capacity())
    {
        return Ok(None);
    }
    source.deleted_origin = deleted.is_some();
    source.hidden = Some(Arc::new(proof));
    Ok(Some((source, parent)))
}

fn fits_private_budget<B: OrmBackend>(
    proof_bytes: usize,
    keys: &Vec<SqlValue>,
    id_capacity: usize,
) -> bool {
    proof_bytes
        .saturating_add(size_of::<SubscriptionEventSource<B>>())
        .saturating_add(keys.replay_heap_bytes())
        .saturating_add(id_capacity)
        <= MAX_PRIVATE_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphql::orm::DefaultBackend;

    #[test]
    fn private_limit_includes_every_boxed_sql_server_key() {
        let key = SqlValue::Int(1).with_mssql_type("INT");
        for keys in [vec![key.clone()], vec![key.clone(), key]] {
            let id_capacity = 8;
            let at_limit = MAX_PRIVATE_BYTES
                - size_of::<SubscriptionEventSource<DefaultBackend>>()
                - (keys.capacity() + keys.len()) * size_of::<SqlValue>()
                - id_capacity;
            assert!(fits_private_budget::<DefaultBackend>(
                at_limit,
                &keys,
                id_capacity
            ));
            assert!(!fits_private_budget::<DefaultBackend>(
                at_limit + 1,
                &keys,
                id_capacity
            ));
        }
    }
}
