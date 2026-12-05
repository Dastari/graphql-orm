//! The auth-bearing bulk write helpers are crate-private and are no longer
//! exported through `graphql_orm::__private::repository_write`.
use graphql_orm::__private::repository_write::{
    __delete_matching_with_auth, __update_where_with_auth,
};

fn main() {
    let _ = (__update_where_with_auth, __delete_matching_with_auth);
}
