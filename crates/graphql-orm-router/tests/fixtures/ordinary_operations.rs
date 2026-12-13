//! Operations that applications send, as the permanent acceptance set for the
//! document limits. Every one of them must run with the default request
//! limits, or with the raised limits its test configures. Never change one to
//! fit a limit; loosen the limit instead.

/// A screen of `lists` lists that each render `components` components. Each
/// component declares the fields it needs, and all share a smaller one.
pub fn screen(lists: usize, components: usize, list: &str) -> String {
    let spreads = (0..components)
        .map(|component| format!("...Component{component} "))
        .collect::<String>();
    let lists = (0..lists)
        .map(|index| {
            format!(
                "list{index}: {list} {{ edges {{ cursor node {{ {spreads} }} }} \
                 pageInfo {{ hasNextPage endCursor }} }} "
            )
        })
        .collect::<String>();
    let components = (0..components)
        .map(|component| {
            format!(
                "fragment Component{component} on Item {{ __typename id title \
                 ... on Book {{ field{component} }} owner {{ __typename id ...Avatar }} \
                 meta {{ createdAt updatedAt }} }} "
            )
        })
        .collect::<String>();
    format!(
        "query Screen {{ {lists} }} {components} \
         fragment Avatar on User {{ __typename id name email \
         avatar(size: 64) {{ url width height }} }}"
    )
}
