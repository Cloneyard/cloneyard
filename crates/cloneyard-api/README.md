# cloneyard-api

The methods of the Cloneyard API as Rust types, and the OpenRPC document built from them. It is `MIT OR Apache-2.0`, so permissive code such as the plugin SDK can depend on it.

## Scope

- `Method`: a method's name, its summary or description, and the types of its params, its result and its errors.
- One type per method, named after it, with `<Method>Params`, `<Method>Result` and `<Method>Error` for the types that are its own: `system::Ping`, `system::Version`, `project::Add`, `project::List`, `repo::Add`, `repo::Scan`, `rules::Show`, `rules::Set`, `property::Set`, `property::Show`, `property::Unset`, `property::Propose`, `decision::Add`, `decision::List`, `decision::Accept`, `decision::Reject`, `decision::Supersede`, `decision::Search`, `account::Add`, `account::List`, `clone::Run`, `clone::List`, `clone::Show`, `clone::Send`, `clone::Stop`, `clone::Attach`, `clone::Resize`, `clone::Events`, `clone::Handoff`, `usage::Projects`, `usage::Tools` and `rpc::Discover`, whose result is the `Document`. `clone::Show`, `clone::Stop` and `clone::Handoff` share `HandleParams`, `clone::Attach` and `clone::Resize` share `TerminalParams`, `decision::Accept` and `decision::Reject` share `NumberParams`, `decision::List` and `decision::Search` share `ListError`, `rules::Show` and `rules::Set` share `Briefing` and `LayerError`, and `property::Set`, `property::Show` and `property::Unset` share `Properties`.
- `repo::ScanResult`, a scan of a repo, whose lists are each a `Capped` list with the number of items it left out, and whose commands each name the script they run, if any.
- `repo::normalize`, the remote of a URL, which the daemon and the CLI share.
- `layer::LayerKind`, whose a layer of rules or properties is: the profile's, a project's or a repo's.
- `property::Key`, the keys of properties, each with the check of its value and the layers that can set it, and `property::Value`, a text or a list of texts.
- `rules::Briefing`, the text a clone starts with, with the sizes of its repo's commands, of the section on its scan, of its decisions and of its handoff, and each `Layer` it was compiled from, of the profile, a project or a repo, and their sizes in tokens against the budget, in which the decisions and the handoff don't count.
- `decision::Decision`, what was settled in a project, with its `Status` and its `Number`, which reads and prints as `D-1`.
- `handoff::Handoff`, what a clone's session leaves for the next one, with its state and four lists, whose open items name the earlier clone that left them.
- `clone::Handle`, a clone's handle such as `CT-0042`, which reads `ct-42` too.
- `MethodError`: the errors a method has of its own, each with a code from 1000 up and its fields as data, and `NoError` for a method without any.
- `document()`: the OpenRPC 1.4.1 document, in JSON Schema draft-07, with params as by-name content descriptors, the errors of each method, and the shared types under `components.schemas`.
- `schema/cloneyard.openrpc.json` at the repo root, which a test keeps equal to `document()`; `UPDATE_SCHEMA=1 cargo test -p cloneyard-api --test schema` rewrites it.

## Out of scope

- The protocol, which lives in `cloneyard-rpc`, and the handlers, which live in the daemon.
- Any dependency on `cloneyard-rpc` or another AGPL crate: `scripts/check-licence-direction` fails CI on a normal or build one.
- Events in the document, until a method needs them.

[ADR 0005](../../docs/adr/0005-api-schema-from-rust-types.md) explains why the schema comes from the types, [ADR 0006](../../docs/adr/0006-permissive-dependency-licences.md) why it never depends on an AGPL crate, and [ADR 0007](../../docs/adr/0007-typed-method-errors.md) how methods fail with errors of their own.
