//! Host code cannot construct `NestedCreatePrepareContext` or
//! `NestedCreateWriteContext` directly: only the runtime nested-create pipeline
//! creates them from an admitted parent write.
use graphql_orm::__private::write_pipeline::{
    NestedCreatePrepareContext, NestedCreateWriteContext,
};
use graphql_orm::graphql::errors::MutationOutcomeTracker;
use graphql_orm::graphql::orm::{GeneratedWriteAdmission, MutationContext, WriteBackend};

fn construct_prepare_context<'p, 'ctx, B: WriteBackend>(
    admission: &'p GeneratedWriteAdmission<'ctx, B>,
) {
    let _ = NestedCreatePrepareContext {
        admission,
        nested_values: Default::default(),
        supplied_keys: Default::default(),
        child_keys: Default::default(),
    };
}

fn construct_write_context<'tx, 'ctx, B: WriteBackend>(
    hook_ctx: &'tx mut MutationContext<'ctx, B>,
    outcome: &'tx MutationOutcomeTracker,
) {
    let _ = NestedCreateWriteContext { hook_ctx, outcome };
}

fn main() {}
