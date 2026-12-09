use super::*;

pub(crate) struct MutationResultInput {
    name: Ident,
    field: Option<(Ident, syn::Type)>,
}

impl Parse for MutationResultInput {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let name: Ident = input.parse()?;

        let field = if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
            let field_name: Ident = input.parse()?;
            input.parse::<Token![:]>()?;
            let field_type: syn::Type = input.parse()?;
            Some((field_name, field_type))
        } else {
            None
        };

        Ok(MutationResultInput { name, field })
    }
}

pub(crate) fn expand(parsed: MutationResultInput) -> proc_macro2::TokenStream {
    let struct_name = &parsed.name;

    if let Some((field_name, field_type)) = parsed.field {
        let result_object = crate::wrapper_object::wrapper_object(quote! {
            #[derive(Debug, Clone)]
            pub struct #struct_name {
                pub success: bool,
                pub error: ::core::option::Option<::std::string::String>,
                pub #field_name: ::core::option::Option<#field_type>,
            }
        });
        quote! {
            #result_object

            impl #struct_name {
                pub fn ok(#field_name: #field_type) -> Self {
                    Self {
                        success: true,
                        error: ::core::option::Option::None,
                        #field_name: ::core::option::Option::Some(#field_name),
                    }
                }

                pub fn err(msg: impl ::core::convert::Into<::std::string::String>) -> Self {
                    Self {
                        success: false,
                        error: ::core::option::Option::Some(msg.into()),
                        #field_name: ::core::option::Option::None,
                    }
                }
            }
        }
    } else {
        let result_object = crate::wrapper_object::wrapper_object(quote! {
            #[derive(Debug, Clone)]
            pub struct #struct_name {
                pub success: bool,
                pub error: ::core::option::Option<::std::string::String>,
            }
        });
        quote! {
            #result_object

            impl #struct_name {
                pub fn ok() -> Self {
                    Self {
                        success: true,
                        error: ::core::option::Option::None,
                    }
                }

                pub fn err(msg: impl ::core::convert::Into<::std::string::String>) -> Self {
                    Self {
                        success: false,
                        error: ::core::option::Option::Some(msg.into()),
                    }
                }
            }
        }
    }
}
