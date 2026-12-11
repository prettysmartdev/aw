//! The procedural macros of `aw-sdk`, used as `#[aw::hook]` and
//! `#[aw::tools]`. See the `aw` crate for their documentation.

mod permissions;

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{
    Attribute, Error, Expr, FnArg, ImplItem, ImplItemFn, ItemImpl, Lit, Meta, Pat, PathArguments, ReturnType, Type,
    parse_macro_input, parse_quote,
};

use crate::permissions::Args;

/// The hook kinds, by the name of their trait.
const KINDS: [&str; 8] = [
    "Driver", "Input", "Context", "Model", "Tools", "Gate", "Prompt", "Output",
];

/// Exports an implementation of a hook trait as one of the component's hook
/// kinds.
///
/// Put it on the `impl` of one of the hook traits. Methods may leave out the
/// trait's last parameter, `next: &Next<Self>`: a hook that does is the end
/// of its stack. A component may export several kinds, one `impl` each, but
/// each kind once; a manifest entry joins every stack its component exports
/// as one instance, unless its `kind` narrows it.
///
/// `permissions(…)` names the capabilities the hook asks for, in the shape
/// of a manifest's `permissions`, with `fs` requests naming only the path
/// the hook sees. They are embedded in the component, where `aw inspect`
/// shows them, `aw add` offers them and `aw check` compares them with what
/// the manifest grants; only the manifest grants anything.
///
/// ```
/// use aw::prelude::*;
///
/// /// Answers from a fixed service.
/// #[derive(serde::Deserialize)]
/// struct Oracle;
///
/// #[aw::hook(permissions(http = ["oracle.example.com:443"], env = ["LANG"]))]
/// impl Model for Oracle {
///     async fn complete(&self, _req: Request) -> aw::Result<Events> {
///         Ok(Events::new([ModelEvent::TextDelta("42".into()), ModelEvent::Stop(StopReason::EndTurn)]))
///     }
/// }
/// ```
///
/// A hook that asks for nothing:
///
/// ```
/// use aw::prelude::*;
///
/// /// Answers every question with its default.
/// #[derive(serde::Deserialize)]
/// struct Defaults;
///
/// #[aw::hook]
/// impl Prompt for Defaults {
///     async fn ask(&self, question: Question) -> aw::Result<String> {
///         question.default_key.ok_or(aw::Error::Unsupported)
///     }
/// }
/// ```
#[proc_macro_attribute]
pub fn hook(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = parse_macro_input!(attr as Args);
    let item = parse_macro_input!(item as ItemImpl);
    expand_hook(item, &args)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

fn expand_hook(mut item: ItemImpl, args: &Args) -> syn::Result<TokenStream2> {
    let Some((_, path, _)) = &item.trait_ else {
        return Err(Error::new(
            item.self_ty.span(),
            "#[aw::hook] goes on an implementation of a hook trait, such as `impl Gate for MyHook`",
        ));
    };
    let kind = path
        .segments
        .last()
        .map(|segment| segment.ident.clone())
        .filter(|ident| KINDS.contains(&ident.to_string().as_str()))
        .ok_or_else(|| {
            Error::new(
                path.span(),
                format!("#[aw::hook] needs a hook trait: one of {}", KINDS.join(", ")),
            )
        })?;
    if kind != "Driver" {
        for method in item.items.iter_mut().filter_map(|item| match item {
            ImplItem::Fn(method) => Some(method),
            _ => None,
        }) {
            if !takes_next(method) {
                method.sig.inputs.push(parse_quote!(_next: &::aw::Next<Self>));
            }
        }
    }
    let self_ty = &item.self_ty;
    let metadata = args.metadata();
    Ok(quote! {
        #item
        ::aw::__export!(#kind, #self_ty);
        #metadata
    })
}

/// Whether the method's last parameter is a `&Next<…>`.
fn takes_next(method: &ImplItemFn) -> bool {
    let Some(FnArg::Typed(last)) = method.sig.inputs.last() else {
        return false;
    };
    let Type::Reference(reference) = &*last.ty else {
        return false;
    };
    let Type::Path(path) = &*reference.elem else {
        return false;
    };
    path.path.segments.last().is_some_and(|segment| segment.ident == "Next")
}

/// Turns the methods of an impl block into the tools of a tools hook, and
/// exports it.
///
/// Each method is a tool:
///
/// - its name is the method's name and its description the doc comment;
/// - it takes `&self` and, if the tool has arguments, one value whose type
///   implements `Deserialize` and `JsonSchema`, which is the schema the model
///   sees (field doc comments included);
/// - it returns a `Result` whose value and error implement `Display`: the
///   value is the tool's result and the error a failed result the model reads.
///
/// Calls whose arguments do not fit get a failed result naming the problem.
/// The hook offers its tools on top of the tools below it, and passes calls
/// to tools it does not have down the stack. Methods may be `async` or not;
/// put helpers in another impl block.
///
/// It takes `permissions(…)` as [`macro@hook`] does.
///
/// ```
/// use aw::prelude::*;
///
/// #[derive(serde::Deserialize)]
/// struct Clock;
///
/// #[derive(serde::Deserialize, schemars::JsonSchema)]
/// struct Zone {
///     /// Hours east of UTC.
///     offset: i8,
/// }
///
/// #[aw::tools]
/// impl Clock {
///     /// Says which hour of the day it is in a time zone.
///     fn hour(&self, zone: Zone) -> Result<String, String> {
///         let utc = 12;
///         Ok(format!("{}:00", (utc + i32::from(zone.offset)).rem_euclid(24)))
///     }
/// }
/// ```
#[proc_macro_attribute]
pub fn tools(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = parse_macro_input!(attr as Args);
    let item = parse_macro_input!(item as ItemImpl);
    expand_tools(item, &args)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

struct Tool {
    name: String,
    method: syn::Ident,
    description: String,
    args: Option<Type>,
    is_async: bool,
    span: Span,
}

fn expand_tools(item: ItemImpl, args: &Args) -> syn::Result<TokenStream2> {
    if let Some((_, path, _)) = &item.trait_ {
        return Err(Error::new(
            path.span(),
            "#[aw::tools] goes on an inherent impl block, such as `impl MyTools { … }`",
        ));
    }
    if !item.generics.params.is_empty() {
        return Err(Error::new(
            item.generics.span(),
            "#[aw::tools] does not support generic hooks",
        ));
    }
    let tools = item
        .items
        .iter()
        .filter_map(|item| match item {
            ImplItem::Fn(method) => Some(tool(method)),
            _ => None,
        })
        .collect::<syn::Result<Vec<_>>>()?;
    if tools.is_empty() {
        return Err(Error::new(
            item.self_ty.span(),
            "#[aw::tools] found no methods to offer as tools",
        ));
    }
    let specs = tools.iter().map(|tool| {
        let Tool {
            name,
            description,
            args,
            span,
            ..
        } = tool;
        match args {
            Some(args) => quote_spanned!(*span=> ::aw::ToolSpec::new::<#args>(#name, #description)),
            None => quote_spanned!(*span=> ::aw::ToolSpec::without_args(#name, #description)),
        }
    });
    let arms = tools.iter().map(|tool| {
        let Tool {
            name,
            method,
            args,
            is_async,
            span,
            ..
        } = tool;
        let wait = is_async.then(|| quote!(.await));
        let run = match args {
            Some(args) => quote_spanned! {*span=>
                match call.args::<#args>() {
                    ::core::result::Result::Ok(args) => self.#method(args) #wait,
                    ::core::result::Result::Err(error) => {
                        return ::core::result::Result::Ok(::aw::tools::export::invalid_args(&call, &error));
                    }
                }
            },
            None => quote_spanned!(*span=> self.#method() #wait),
        };
        quote! {
            #name => ::core::result::Result::Ok(::aw::tools::export::outcome(&call, #run)),
        }
    });
    let self_ty = &item.self_ty;
    let metadata = args.metadata();
    Ok(quote! {
        #item
        #metadata

        impl ::aw::Tools for #self_ty {
            async fn list(&self, next: &::aw::Next<Self>) -> ::aw::Result<::std::vec::Vec<::aw::ToolSpec>> {
                let mut tools = ::std::vec![#(#specs),*];
                tools.extend(next.list().await?);
                ::core::result::Result::Ok(tools)
            }

            async fn call(&self, call: ::aw::ToolCall, next: &::aw::Next<Self>) -> ::aw::Result<::aw::ToolResult> {
                match call.name.as_str() {
                    #(#arms)*
                    _ => next.call(call).await,
                }
            }
        }

        ::aw::__export!(Tools, #self_ty);
    })
}

fn tool(method: &ImplItemFn) -> syn::Result<Tool> {
    let sig = &method.sig;
    let mut inputs = sig.inputs.iter();
    match inputs.next() {
        Some(FnArg::Receiver(receiver)) if receiver.reference.is_some() && receiver.mutability.is_none() => {}
        _ => {
            return Err(Error::new(
                sig.ident.span(),
                "a tool method takes `&self`; put helpers that do not in another impl block",
            ));
        }
    }
    let args = match inputs.next() {
        None => None,
        Some(FnArg::Typed(arg)) if matches!(*arg.pat, Pat::Ident(_) | Pat::Wild(_)) => Some((*arg.ty).clone()),
        Some(arg) => {
            return Err(Error::new(
                arg.span(),
                "a tool's arguments are one value, such as `args: ReadArgs`",
            ));
        }
    };
    if let Some(extra) = inputs.next() {
        return Err(Error::new(
            extra.span(),
            "a tool takes one arguments value; gather its arguments in a struct",
        ));
    }
    if !returns_result(&sig.output) {
        return Err(Error::new(
            sig.output.span(),
            "a tool returns a `Result` whose value and error implement `Display`",
        ));
    }
    let description = doc(&method.attrs);
    if description.is_empty() {
        return Err(Error::new(
            sig.ident.span(),
            "a tool needs a doc comment: it is the description the model reads",
        ));
    }
    let name = sig.ident.to_string();
    Ok(Tool {
        name: name.strip_prefix("r#").unwrap_or(&name).to_string(),
        method: sig.ident.clone(),
        description,
        args,
        is_async: sig.asyncness.is_some(),
        span: sig.span(),
    })
}

fn returns_result(output: &ReturnType) -> bool {
    let ReturnType::Type(_, ty) = output else {
        return false;
    };
    let Type::Path(path) = &**ty else {
        return false;
    };
    path.path.segments.last().is_some_and(|segment| {
        segment.ident == "Result" && !matches!(segment.arguments, PathArguments::Parenthesized(_))
    })
}

/// The doc comment of an item, with each line's leading space removed.
fn doc(attrs: &[Attribute]) -> String {
    let lines: Vec<String> = attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .filter_map(|attr| match &attr.meta {
            Meta::NameValue(pair) => match &pair.value {
                Expr::Lit(lit) => match &lit.lit {
                    Lit::Str(text) => Some(text.value()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        })
        .map(|line| line.strip_prefix(' ').unwrap_or(&line).trim_end().to_string())
        .collect();
    lines.join("\n").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(f: fn(ItemImpl, &Args) -> syn::Result<TokenStream2>, item: TokenStream2) -> String {
        match f(syn::parse2(item).expect("test input parses"), &Args::default()) {
            Ok(tokens) => tokens.to_string(),
            Err(error) => format!("error: {error}"),
        }
    }

    #[test]
    fn hooks_get_next_and_an_export() {
        let out = expand(
            expand_hook,
            quote! {
                impl aw::Gate for Mine {
                    async fn check(&self, request: CheckRequest) -> aw::Result<Decision> { todo!() }
                }
            },
        );
        assert!(out.contains("_next : & :: aw :: Next < Self >"), "{out}");
        assert!(out.contains(":: aw :: __export ! (Gate , Mine)"), "{out}");
    }

    #[test]
    fn middleware_keeps_its_next() {
        let out = expand(
            expand_hook,
            quote! {
                impl Context for Mine {
                    async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> { todo!() }
                }
            },
        );
        assert!(!out.contains("_next"), "{out}");
    }

    #[test]
    fn drivers_have_no_next() {
        let out = expand(
            expand_hook,
            quote! { impl Driver for Loop { async fn run(&self) -> aw::Result<()> { todo!() } } },
        );
        assert!(!out.contains("_next"), "{out}");
    }

    #[test]
    fn hook_rejects_other_traits() {
        let out = expand(expand_hook, quote! { impl Display for Mine {} });
        assert!(out.starts_with("error: #[aw::hook] needs a hook trait"), "{out}");
        let out = expand(expand_hook, quote! { impl Mine {} });
        assert!(out.starts_with("error: #[aw::hook] goes on an implementation"), "{out}");
    }

    #[test]
    fn tools_come_from_methods() {
        let out = expand(
            expand_tools,
            quote! {
                impl Files {
                    /// Reads a file.
                    ///
                    /// Relative to the root.
                    async fn read_file(&self, args: ReadArgs) -> Result<String, Error> { todo!() }
                    /// Says hello.
                    fn hello(&self) -> Result<String, Infallible> { todo!() }
                }
            },
        );
        assert!(
            out.contains(
                r#":: aw :: ToolSpec :: new :: < ReadArgs > ("read_file" , "Reads a file.\n\nRelative to the root.")"#
            ),
            "{out}"
        );
        assert!(
            out.contains(r#":: aw :: ToolSpec :: without_args ("hello" , "Says hello.")"#),
            "{out}"
        );
        assert!(out.contains("self . read_file (args) . await"), "{out}");
        assert!(out.contains("self . hello ()"), "{out}");
        assert!(!out.contains("self . hello () . await"), "{out}");
        assert!(out.contains("_ => next . call (call) . await"), "{out}");
        assert!(out.contains("tools . extend (next . list () . await ?)"), "{out}");
        assert!(out.contains(":: aw :: __export ! (Tools , Files)"), "{out}");
    }

    #[test]
    fn tools_explain_their_rules() {
        let cases = [
            (
                quote! { impl Files { fn f(&self) -> Result<String, E> {} } },
                "needs a doc comment",
            ),
            (
                quote! { impl Files { /// D.
                fn f(&self) -> String {} } },
                "returns a `Result`",
            ),
            (
                quote! { impl Files { /// D.
                fn f(&self, a: A, b: B) -> Result<(), E> {} } },
                "one arguments value",
            ),
            (
                quote! { impl Files { /// D.
                fn f() -> Result<(), E> {} } },
                "takes `&self`",
            ),
            (quote! { impl Files {} }, "found no methods"),
            (quote! { impl Tools for Files {} }, "inherent impl block"),
        ];
        for (input, message) in cases {
            let out = expand(expand_tools, input);
            assert!(out.contains(message), "{out}");
        }
    }

    #[test]
    fn raw_identifiers_lose_their_prefix() {
        let out = expand(
            expand_tools,
            quote! { impl Files { /// Matches.
            fn r#match(&self) -> Result<String, E> {} } },
        );
        assert!(out.contains(r#"without_args ("match""#), "{out}");
    }
}
