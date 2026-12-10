//! Dedicated native static-offering reset and rebind authorization.

mod prepare;
mod rebind;
mod validation;

pub(super) use validation::validate_static_reset_graph;
