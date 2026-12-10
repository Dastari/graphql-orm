//! Transactional retention purge for deleting-session run checkpoints.

mod context;
mod prerequisites;
mod purge;
mod run_graph;

pub(super) use purge::purge_checkpoint_rows;
