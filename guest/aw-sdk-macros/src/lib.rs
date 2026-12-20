//! The procedural macros of `aw-sdk`, used as `#[aw::hook]` and
//! `#[aw::tools]`. See the `aw` crate for their documentation.

mod config;
mod metadata;
mod permissions;
mod settings;

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{
    Attribute, DeriveInput, Error, Expr, FnArg, ImplItem, ImplItemFn, ItemImpl, Lit, LitStr, Meta, Pat, PathArguments,
    ReceiverKind, ReturnType, Token, Type, parse_macro_input, parse_quote,
};

use crate::metadata::Args;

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
/// of a manifest's `permissions`, with `fs` requests naming only the mode
/// and, optionally, the `guest` path the hook expects (without it, the hook
/// sees whatever directory it is granted at its host path), and `terminal`
/// alone for `terminal = true` (`manifest`, `suggest` and `stdio` the same). They are
/// embedded in the component, where `aw inspect` shows them, `aw add`
/// offers them and `aw check` compares them with what the manifest grants;
/// only the manifest grants anything. `requires = [">=0.2"]` names the aw
/// versions the component needs, which the host checks before anything
/// else.
///
/// On a model hook, each `setup(…)` is a preset `aw init` and `aw add` offer
/// to set the hook up for one provider: `id`, `label`, `model` (the config
/// key of the model id), `models` (recommended first), and optionally
/// `key(env, config)`, `endpoint(config, default, env)`, `http` and literal
/// `config(…)`. A model hook that does not implement `models` gets one: a
/// middleware's passes the call on, an end's lists its presets' models.
///
/// On an input hook, `commands(name = "summary", …)` names the slash
/// commands it dispatches, without the `/`, for help and completion.
///
/// The examples are on `aw::hook`, where they compile against the SDK.
#[proc_macro_attribute]
pub fn hook(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = parse_macro_input!(attr as Args);
    let item = parse_macro_input!(item as ItemImpl);
    expand_hook(item, &args)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

fn expand_hook(mut item: ItemImpl, args: &Args) -> syn::Result<TokenStream2> {
    let Some((path, _)) = &item.trait_ else {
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
    if let (Some(span), false) = (args.setup_span, kind == "Model") {
        return Err(Error::new(span, "`setup(…)` goes on a model hook: `impl Model for …`"));
    }
    if let (Some((span, _)), false) = (&args.commands, kind == "Input") {
        return Err(Error::new(
            *span,
            "`commands(…)` goes on an input hook: `impl Input for …`",
        ));
    }
    if kind == "Model" {
        add_models(&mut item, args);
    }
    if kind == "Input" {
        add_waiting(&mut item);
    }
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

/// Gives a model hook without `models` one: a middleware's, whose
/// `complete` takes `next`, passes the call on; an end's lists its setup
/// presets' models, or is the trait's default, unsupported, without them.
fn add_models(item: &mut ItemImpl, args: &Args) {
    let methods = || {
        item.items.iter().filter_map(|item| match item {
            ImplItem::Fn(method) => Some(method),
            _ => None,
        })
    };
    if methods().any(|method| method.sig.ident == "models") {
        return;
    }
    let middleware = methods().any(|method| method.sig.ident == "complete" && takes_next(method));
    let models: ImplItemFn = if middleware {
        parse_quote! {
            async fn models(&self, next: &::aw::Next<Self>) -> ::aw::Result<::std::vec::Vec<::aw::ModelInfo>> {
                next.models().await
            }
        }
    } else {
        let presets = args.preset_models();
        if presets.is_empty() {
            return;
        }
        parse_quote! {
            async fn models(&self, _next: &::aw::Next<Self>) -> ::aw::Result<::std::vec::Vec<::aw::ModelInfo>> {
                ::core::result::Result::Ok(::std::vec![#(::aw::ModelInfo::new(#presets)),*])
            }
        }
    };
    item.items.push(ImplItem::Fn(models));
}

/// Gives input middleware, whose `next` takes `next`, the `take_waiting` and
/// `waiting` it leaves out, passing each call on to the next input hook. An
/// end keeps the trait's defaults: it doesn't queue.
fn add_waiting(item: &mut ItemImpl) {
    let methods = || {
        item.items.iter().filter_map(|item| match item {
            ImplItem::Fn(method) => Some(method),
            _ => None,
        })
    };
    if !methods().any(|method| method.sig.ident == "next" && takes_next(method)) {
        return;
    }
    let has = |name: &str| methods().any(|method| method.sig.ident == name);
    let mut added: Vec<ImplItemFn> = Vec::new();
    if !has("take_waiting") {
        added.push(parse_quote! {
            async fn take_waiting(&self, next: &::aw::Next<Self>) -> ::aw::Result<::std::vec::Vec<::aw::Message>> {
                next.take_waiting().await
            }
        });
    }
    if !has("waiting") {
        added.push(parse_quote! {
            async fn waiting(&self, next: &::aw::Next<Self>) -> ::aw::Result<()> {
                next.waiting().await
            }
        });
    }
    item.items.extend(added.into_iter().map(ImplItem::Fn));
}

/// Declares every key of a hook's config struct in the component's
/// `aw:metadata`: its serde name, the first paragraph of its doc comment,
/// its type, its default and whether it is required, so the host checks a
/// manifest's config against it and tells the model how to write it.
/// `#[config(…)]` on a field takes `default = <literal or list of
/// literals>`, `default_doc = "…"` for a default worked out at run time,
/// `one_of = ["a", "b"]` or `any` (legacy `json`) when the field's type does not say,
/// `secret` for a string, `secrets` for references inside opaque values,
/// `hidden` for a key aw sets itself, `doc = "…"` and `key = "…"`. A field
/// with `#[serde(default = "…")]` must say its default; `#[serde(skip)]`
/// fields are not keys. The struct must use `#[serde(deny_unknown_fields)]`;
/// nested types derive `ConfigShape`.
///
/// The examples are on `aw::Config`, where they compile against the SDK.
#[proc_macro_derive(Config, attributes(config, serde))]
pub fn derive_config(item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    config::expand(&input).unwrap_or_else(Error::into_compile_error).into()
}

/// Describes a nested closed struct, deliberately open struct, or unit enum.
#[proc_macro_derive(ConfigShape, attributes(config, serde))]
pub fn derive_config_shape(item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    config::expand_shape(&input)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

/// Declares the fields of a hook's config struct marked `#[setting(…)]` as
/// settings: config keys that flags and slash commands can set. Each takes
/// `flag` (or `flag = "name"`), `runtime`, `command` (or
/// `command = "name"`, with `runtime`), `values = models` or
/// `values = ["a", "b"]` for a picker, `one_of = ["a", "b"]` or `json` for
/// its type when the field's type does not say, `default = <literal>`,
/// `doc = "…"` (else the doc comment) and `key = "…"` (else the field's
/// serde name). A `Secret` field cannot be a setting.
///
/// The examples are on `aw::Settings`, where they compile against the SDK.
#[proc_macro_derive(Settings, attributes(setting))]
pub fn derive_settings(item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    settings::expand(&input)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

/// Turns the methods of an impl block into slash commands, and exports them
/// as the component's `aw:hooks/commands`.
///
/// Each method is a command: its name is the method's, and its summary the
/// first line of its doc comment. It takes `&self` and, optionally,
/// `args: &str`, the rest of the line; it returns `aw::Result<Outcome>`.
/// `#[command(name = "…", summary = "…", args = "<hint>")]` overrides the
/// name and summary and shows the arguments in help. The hook's value is
/// the one its other kinds share, made by `Init`.
///
/// The example is on `aw::commands`, where it compiles against the SDK.
#[proc_macro_attribute]
pub fn commands(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr = TokenStream2::from(attr);
    let item = parse_macro_input!(item as ItemImpl);
    if !attr.is_empty() {
        return Error::new(attr.span(), "#[aw::commands] takes no arguments")
            .into_compile_error()
            .into();
    }
    expand_commands(item).unwrap_or_else(Error::into_compile_error).into()
}

struct Command {
    name: String,
    summary: String,
    args_hint: Option<String>,
    method: syn::Ident,
    takes_args: bool,
    is_async: bool,
    span: Span,
}

/// `#[command(…)]` on a command method.
#[derive(Default)]
struct CommandMarks {
    name: Option<String>,
    summary: Option<String>,
    args: Option<String>,
}

impl syn::parse::Parse for CommandMarks {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        let mut marks = CommandMarks::default();
        while !input.is_empty() {
            let key: syn::Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            let value = input.parse::<LitStr>()?.value();
            match key.to_string().as_str() {
                "name" => marks.name = Some(value),
                "summary" => marks.summary = Some(value),
                "args" => marks.args = Some(value),
                _ => {
                    return Err(Error::new(
                        key.span(),
                        "expected `name`, `summary` or `args`, as in `#[command(args = \"<model>\")]`",
                    ));
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(marks)
    }
}

fn expand_commands(mut item: ItemImpl) -> syn::Result<TokenStream2> {
    if let Some((path, _)) = &item.trait_ {
        return Err(Error::new(
            path.span(),
            "#[aw::commands] goes on an inherent impl block, such as `impl MyHook { … }`",
        ));
    }
    if !item.generics.params.is_empty() {
        return Err(Error::new(
            item.generics.span(),
            "#[aw::commands] does not support generic hooks",
        ));
    }
    let mut commands = Vec::new();
    for item in &mut item.items {
        if let ImplItem::Fn(method) = item {
            commands.push(command(method)?);
        }
    }
    if commands.is_empty() {
        return Err(Error::new(
            item.self_ty.span(),
            "#[aw::commands] found no methods to offer as commands",
        ));
    }
    for (index, command) in commands.iter().enumerate() {
        if commands[..index].iter().any(|other| other.name == command.name) {
            return Err(Error::new(
                command.span,
                format!("command `{}` is given twice", command.name),
            ));
        }
    }
    let specs = commands.iter().map(|command| {
        let Command {
            name,
            summary,
            args_hint,
            span,
            ..
        } = command;
        let hint = args_hint.as_ref().map(|hint| quote!(.args_hint(#hint)));
        quote_spanned!(*span=> ::aw::commands::CommandSpec::new(#name, #summary) #hint)
    });
    let arms = commands.iter().map(|command| {
        let Command {
            name,
            method,
            takes_args,
            is_async,
            span,
            ..
        } = command;
        let wait = is_async.then(|| quote!(.await));
        let call = if *takes_args {
            quote_spanned!(*span=> self.#method(args) #wait)
        } else {
            quote_spanned!(*span=> self.#method() #wait)
        };
        quote!(#name => #call,)
    });
    let self_ty = &item.self_ty;
    Ok(quote! {
        #item

        impl ::aw::Commands for #self_ty {
            async fn list(&self) -> ::aw::Result<::std::vec::Vec<::aw::commands::CommandSpec>> {
                ::core::result::Result::Ok(::std::vec![#(#specs),*])
            }

            async fn invoke(&self, name: &str, args: &str) -> ::aw::Result<::aw::commands::Outcome> {
                let _ = args;
                match name {
                    #(#arms)*
                    _ => ::core::result::Result::Err(::aw::commands::export::unknown(name)),
                }
            }
        }

        ::aw::__export!(Commands, #self_ty);
    })
}

/// A command method, with its `#[command(…)]` removed.
fn command(method: &mut ImplItemFn) -> syn::Result<Command> {
    let mut marks = CommandMarks::default();
    let mut kept = Vec::new();
    for attr in std::mem::take(&mut method.attrs) {
        if attr.path().is_ident("command") {
            marks = attr.parse_args()?;
        } else {
            kept.push(attr);
        }
    }
    method.attrs = kept;
    let sig = &method.sig;
    let mut inputs = sig.inputs.iter();
    match inputs.next() {
        Some(FnArg::Receiver(receiver)) if matches!(receiver.kind, ReceiverKind::Reference(_, _, None)) => {}
        _ => {
            return Err(Error::new(
                sig.ident.span(),
                "a command method takes `&self`; put helpers that do not in another impl block",
            ));
        }
    }
    let takes_args = match inputs.next() {
        None => false,
        Some(FnArg::Typed(arg)) if matches!(&*arg.ty, Type::Reference(reference) if matches!(&*reference.elem, Type::Path(path) if path.path.is_ident("str"))) => {
            true
        }
        Some(arg) => {
            return Err(Error::new(
                arg.span(),
                "a command takes the rest of the line as `args: &str`",
            ));
        }
    };
    if let Some(extra) = inputs.next() {
        return Err(Error::new(extra.span(), "a command takes only `args: &str`"));
    }
    if !returns_result(&sig.output) {
        return Err(Error::new(sig.output.span(), "a command returns `aw::Result<Outcome>`"));
    }
    let ident = sig.ident.to_string();
    let name = marks
        .name
        .unwrap_or_else(|| ident.strip_prefix("r#").unwrap_or(&ident).to_string());
    if !(name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'))
    {
        return Err(Error::new(
            sig.ident.span(),
            format!("`{name}` is not a command name: use lowercase letters, digits, `-` and `_`"),
        ));
    }
    let summary = match marks.summary {
        Some(summary) => summary,
        None => doc(&method.attrs).lines().next().unwrap_or_default().to_string(),
    };
    if summary.is_empty() {
        return Err(Error::new(
            sig.ident.span(),
            "a command needs a doc comment, or `#[command(summary = \"…\")]`: it is what /help shows",
        ));
    }
    Ok(Command {
        name,
        summary,
        args_hint: marks.args,
        method: sig.ident.clone(),
        takes_args,
        is_async: sig.asyncness.is_some(),
        span: sig.span(),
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
/// - an optional final `progress: aw::Progress` receives the call's live
///   progress handle and stays out of the schema;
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
/// The example is on `aw::tools`, where it compiles against the SDK.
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
    progress: bool,
    is_async: bool,
    span: Span,
}

fn expand_tools(item: ItemImpl, args: &Args) -> syn::Result<TokenStream2> {
    if let Some(span) = args.setup_span.or(args.commands.as_ref().map(|(span, _)| *span)) {
        return Err(Error::new(span, "#[aw::tools] takes only `permissions(…)`"));
    }
    if let Some((path, _)) = &item.trait_ {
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
            progress,
            is_async,
            span,
            ..
        } = tool;
        let wait = is_async.then(|| quote!(.await));
        let handle = progress.then(|| quote!(call.progress()));
        let extra = progress.then(|| quote!(, #handle));
        let run = match args {
            Some(args) => quote_spanned! {*span=>
                match call.args::<#args>() {
                    ::core::result::Result::Ok(args) => self.#method(args #extra) #wait,
                    ::core::result::Result::Err(error) => {
                        return ::core::result::Result::Ok(::aw::tools::export::invalid_args(&call, &error));
                    }
                }
            },
            None => quote_spanned!(*span=> self.#method(#handle) #wait),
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
        Some(FnArg::Receiver(receiver)) if matches!(receiver.kind, ReceiverKind::Reference(_, _, None)) => {}
        _ => {
            return Err(Error::new(
                sig.ident.span(),
                "a tool method takes `&self`; put helpers that do not in another impl block",
            ));
        }
    }
    let progress = matches!(sig.inputs.last(), Some(FnArg::Typed(arg))
        if matches!(&*arg.ty, Type::Path(path) if path.path.segments.last().is_some_and(|s| s.ident == "Progress")));
    if progress {
        inputs.next_back();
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
        progress,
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

    fn expand_with(
        f: fn(ItemImpl, &Args) -> syn::Result<TokenStream2>,
        args: TokenStream2,
        item: TokenStream2,
    ) -> String {
        let args: Args = syn::parse2(args).expect("test arguments parse");
        match f(syn::parse2(item).expect("test input parses"), &args) {
            Ok(tokens) => tokens.to_string(),
            Err(error) => format!("error: {error}"),
        }
    }

    #[test]
    fn model_middleware_passes_models_on() {
        let out = expand(
            expand_hook,
            quote! {
                impl Model for Retry {
                    async fn complete(&self, req: Request, next: &Next<Self>) -> aw::Result<Events> { todo!() }
                }
            },
        );
        assert!(
            out.contains("async fn models (& self , next : & :: aw :: Next < Self >)"),
            "{out}"
        );
        assert!(out.contains("next . models () . await"), "{out}");
    }

    #[test]
    fn input_middleware_passes_waiting_messages_on() {
        let out = expand(
            expand_hook,
            quote! {
                impl Input for Rewrite {
                    async fn next(&self, next: &Next<Self>) -> aw::Result<Option<Message>> { todo!() }
                }
            },
        );
        assert!(out.contains("next . take_waiting () . await"), "{out}");
        assert!(out.contains("next . waiting () . await"), "{out}");
        let end = expand(
            expand_hook,
            quote! { impl Input for End { async fn next(&self) -> aw::Result<Option<Message>> { todo!() } } },
        );
        assert!(!end.contains("fn take_waiting"), "{end}");
        assert!(!end.contains("fn waiting"), "{end}");
        let own = expand(
            expand_hook,
            quote! {
                impl Input for Rewrite {
                    async fn next(&self, next: &Next<Self>) -> aw::Result<Option<Message>> { todo!() }
                    async fn take_waiting(&self, next: &Next<Self>) -> aw::Result<Vec<Message>> { todo!() }
                }
            },
        );
        assert_eq!(own.matches("fn take_waiting").count(), 1, "{own}");
        assert!(own.contains("next . waiting () . await"), "{own}");
    }

    #[test]
    fn model_ends_list_their_presets() {
        let out = expand_with(
            expand_hook,
            quote! { setup(id = "a", label = "A", model = "model", models = ["m1", "m2"]) },
            quote! {
                impl Model for End {
                    async fn complete(&self, req: Request) -> aw::Result<Events> { todo!() }
                }
            },
        );
        assert!(
            out.contains(r#":: aw :: ModelInfo :: new ("m1") , :: aw :: ModelInfo :: new ("m2")"#),
            "{out}"
        );
        let without = expand(
            expand_hook,
            quote! { impl Model for End { async fn complete(&self, req: Request) -> aw::Result<Events> { todo!() } } },
        );
        assert!(!without.contains("fn models"), "{without}");
        let own = expand_with(
            expand_hook,
            quote! { setup(id = "a", label = "A", model = "model", models = ["m1"]) },
            quote! {
                impl Model for End {
                    async fn complete(&self, req: Request) -> aw::Result<Events> { todo!() }
                    async fn models(&self) -> aw::Result<Vec<ModelInfo>> { todo!() }
                }
            },
        );
        assert!(!own.contains("ModelInfo :: new"), "{own}");
    }

    #[test]
    fn setup_and_commands_go_on_their_kinds() {
        let out = expand_with(
            expand_hook,
            quote! { setup(id = "a", label = "A", model = "model", models = ["m"]) },
            quote! { impl Gate for Mine { async fn check(&self, request: CheckRequest) -> aw::Result<Decision> { todo!() } } },
        );
        assert!(out.starts_with("error: `setup(…)` goes on a model hook"), "{out}");
        let out = expand_with(
            expand_hook,
            quote! { commands(help = "Help") },
            quote! { impl Model for Mine { async fn complete(&self, req: Request) -> aw::Result<Events> { todo!() } } },
        );
        assert!(out.starts_with("error: `commands(…)` goes on an input hook"), "{out}");
        let out = expand_with(
            expand_tools,
            quote! { commands(help = "Help") },
            quote! { impl Files {} },
        );
        assert!(
            out.starts_with("error: #[aw::tools] takes only `permissions(…)`"),
            "{out}"
        );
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

    fn expand_commands_of(item: TokenStream2) -> String {
        match expand_commands(syn::parse2(item).expect("test input parses")) {
            Ok(tokens) => tokens.to_string(),
            Err(error) => format!("error: {error}"),
        }
    }

    #[test]
    fn commands_come_from_methods() {
        let out = expand_commands_of(quote! {
            impl Compact {
                /// Compacts the conversation now.
                ///
                /// Keeps the last turns.
                async fn compact(&self, args: &str) -> aw::Result<Outcome> { todo!() }
                #[command(name = "dream-on", summary = "Dreams.", args = "<topic>")]
                fn dream(&self) -> aw::Result<Outcome> { todo!() }
            }
        });
        assert!(
            out.contains(r#":: aw :: commands :: CommandSpec :: new ("compact" , "Compacts the conversation now.")"#),
            "{out}"
        );
        assert!(
            out.contains(r#"CommandSpec :: new ("dream-on" , "Dreams.") . args_hint ("<topic>")"#),
            "{out}"
        );
        assert!(out.contains(r#""compact" => self . compact (args) . await"#), "{out}");
        assert!(out.contains(r#""dream-on" => self . dream ()"#), "{out}");
        assert!(!out.contains("# [command"), "{out}");
        assert!(out.contains(":: aw :: __export ! (Commands , Compact)"), "{out}");
    }

    #[test]
    fn commands_explain_their_rules() {
        let cases = [
            (
                quote! { impl C { async fn c(&self) -> aw::Result<Outcome> {} } },
                "needs a doc comment",
            ),
            (
                quote! { impl C { /// D.
                fn c(&self, n: u32) -> aw::Result<Outcome> {} } },
                "`args: &str`",
            ),
            (
                quote! { impl C { /// D.
                fn c(&self) -> Outcome {} } },
                "returns `aw::Result<Outcome>`",
            ),
            (
                quote! { impl C { /// D.
                fn Cmd(&self) -> aw::Result<Outcome> {} } },
                "not a command name",
            ),
            (quote! { impl C {} }, "found no methods"),
            (quote! { impl Commands for C {} }, "inherent impl block"),
            (
                quote! { impl C { /// D.
                #[command(alias = "x")] fn c(&self) -> aw::Result<Outcome> {} } },
                "expected `name`",
            ),
        ];
        for (input, message) in cases {
            let out = expand_commands_of(input);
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
