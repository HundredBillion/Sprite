use proc_macro::TokenStream;
use quote::{format_ident, quote};

fn expand_test(
    args: proc_macro2::TokenStream,
    input: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    if !args.is_empty() {
        return syn::Error::new_spanned(
            args,
            "#[sprite_ui::test] does not accept attribute arguments",
        )
        .into_compile_error();
    }

    let item_fn = match syn::parse2::<syn::ItemFn>(input) {
        Ok(item_fn) => item_fn,
        Err(err) => return err.into_compile_error(),
    };

    let is_async = item_fn.sig.asyncness.is_some();
    let param_count = item_fn.sig.inputs.len();

    if !is_async && param_count == 0 {
        return quote! {
            #[::core::prelude::v1::test]
            #item_fn
        };
    }

    let fn_ident = &item_fn.sig.ident;
    let fn_name = fn_ident.to_string();
    let attrs = &item_fn.attrs;
    let vis = &item_fn.vis;
    let output = &item_fn.sig.output;
    let block = &item_fn.block;

    if is_async && param_count == 0 {
        let inner_ident = format_ident!("__sprite_ui_async_test_{}", fn_ident);
        return quote! {
            #[::core::prelude::v1::test]
            #(#attrs)*
            #vis fn #fn_ident() #output {
                async fn #inner_ident() #output #block
                let __cx = ::sprite_ui::TestAppContext::with_name(#fn_name);
                let __executor = __cx.executor();
                let __res = __executor.block_test(#inner_ident());
                __cx.run_until_parked();
                __res
            }
        };
    }

    if param_count == 1 {
        let Some(first_arg) = item_fn.sig.inputs.first() else {
            return syn::Error::new_spanned(
                &item_fn.sig.inputs,
                "expected `&mut TestAppContext` parameter",
            )
            .into_compile_error();
        };
        let pat_type = match first_arg {
            syn::FnArg::Typed(pt) => pt,
            syn::FnArg::Receiver(recv) => {
                return syn::Error::new_spanned(
                    recv,
                    "#[sprite_ui::test] does not accept a `self` receiver",
                )
                .into_compile_error();
            }
        };
        let param_pat = &pat_type.pat;
        let param_ty = &pat_type.ty;

        if is_async {
            let inner_ident = format_ident!("__sprite_ui_async_test_{}", fn_ident);
            return quote! {
                #[::core::prelude::v1::test]
                #(#attrs)*
                #vis fn #fn_ident() #output {
                    async fn #inner_ident(#param_pat: #param_ty) #output #block
                    let mut __cx = ::sprite_ui::TestAppContext::with_name(#fn_name);
                    let __executor = __cx.executor();
                    let __res = __executor.block_test(#inner_ident(&mut __cx));
                    __cx.run_until_parked();
                    __res
                }
            };
        }

        let inner_ident = format_ident!("__sprite_ui_sync_test_{}", fn_ident);
        return quote! {
            #[::core::prelude::v1::test]
            #(#attrs)*
            #vis fn #fn_ident() #output {
                fn #inner_ident(#param_pat: #param_ty) #output #block
                let mut __cx = ::sprite_ui::TestAppContext::with_name(#fn_name);
                let __res = #inner_ident(&mut __cx);
                __cx.run_until_parked();
                __res
            }
        };
    }

    syn::Error::new_spanned(
        &item_fn.sig.inputs,
        "#[sprite_ui::test] accepts at most one `&mut TestAppContext` parameter",
    )
    .into_compile_error()
}

/// Attribute macro marking a `sprite-ui` unit test.
#[proc_macro_attribute]
pub fn test(args: TokenStream, input: TokenStream) -> TokenStream {
    expand_test(args.into(), input.into()).into()
}

#[cfg(test)]
mod tests {
    use super::expand_test;
    use quote::quote;

    #[test]
    fn expands_valid_test_fn_and_preserves_attributes() {
        let output = expand_test(
            quote! {},
            quote! {
                #[ignore]
                fn sample_test() {
                    assert_eq!(2 + 2, 4);
                }
            },
        );
        let rendered = output.to_string();
        assert!(rendered.contains(":: core :: prelude :: v1 :: test"));
        assert!(rendered.contains("# [ignore]"));
        assert!(rendered.contains("fn sample_test ()"));
        assert!(!rendered.contains("TestAppContext"));
    }

    #[test]
    fn expands_one_arg_sync_and_async_test_fns() {
        let sync_out = expand_test(
            quote! {},
            quote! {
                #[ignore]
                fn with_cx(cx: &mut sprite_ui::TestAppContext,) {
                    let _ = cx.test_function_name();
                }
            },
        )
        .to_string();
        assert!(sync_out.contains(":: core :: prelude :: v1 :: test"));
        assert!(sync_out.contains("# [ignore]"));
        assert!(sync_out.contains("TestAppContext :: with_name (\"with_cx\")"));
        assert!(sync_out.contains("run_until_parked"));

        let async_out = expand_test(
            quote! {},
            quote! {
                async fn async_with_cx(cx: &mut TestAppContext) {
                    let _ = cx.test_function_name();
                }
            },
        )
        .to_string();
        assert!(async_out.contains("block_test"));
        assert!(async_out.contains("TestAppContext :: with_name (\"async_with_cx\")"));
        assert!(async_out.contains("run_until_parked"));

        let async_no_arg = expand_test(
            quote! {},
            quote! {
                async fn async_plain() {}
            },
        )
        .to_string();
        assert!(async_no_arg.contains("block_test"));
        assert!(async_no_arg.contains("TestAppContext :: with_name (\"async_plain\")"));
    }

    #[test]
    fn rejects_non_empty_arguments() {
        let output = expand_test(
            quote! { retries = 2 },
            quote! {
                fn sample_test() {}
            },
        );
        let rendered = output.to_string();
        assert!(rendered.contains("compile_error"));
        assert!(rendered.contains("does not accept attribute arguments"));
    }

    #[test]
    fn rejects_non_function_item_and_too_many_params() {
        let non_fn = expand_test(quote! {}, quote! { struct NotAFn; }).to_string();
        assert!(non_fn.contains("compile_error"));

        let too_many = expand_test(
            quote! {},
            quote! {
                fn bad_sig(a: &mut TestAppContext, b: usize) {}
            },
        )
        .to_string();
        assert!(too_many.contains("compile_error"));
    }
}
