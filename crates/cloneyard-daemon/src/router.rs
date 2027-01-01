use std::future;
use std::sync::Arc;

use cloneyard_api::rpc::Discover;
use cloneyard_api::system::{Ping, PingResult, Version, VersionResult};
use cloneyard_api::{account, clone, decision, project, property, repo, rules, usage};
use cloneyard_rpc::{Error, HandlerError, Router};

use crate::node::Node;

/// Makes a handler of `$function`, which takes the node and, unless `()` follows, the params.
macro_rules! call {
    ($node:ident, $function:path) => {{
        let node = Arc::clone(&$node);
        move |params| {
            let node = Arc::clone(&node);
            async move { reply($function(&node, params).await) }
        }
    }};
    ($node:ident, $function:path, ()) => {{
        let node = Arc::clone(&$node);
        move |()| {
            let node = Arc::clone(&node);
            async move { reply($function(&node).await.map(Ok)) }
        }
    }};
}

pub(crate) fn router(node: Arc<Node>) -> Router {
    let document = cloneyard_api::document();
    let router = Router::new()
        .handle::<Version>(|()| async {
            Ok(VersionResult {
                version: env!("CARGO_PKG_VERSION").to_owned(),
            })
        })
        .handle::<project::Add>(call!(node, crate::project::add))
        .handle::<project::List>(call!(node, crate::project::list, ()))
        .handle::<project::Remove>(call!(node, crate::project::remove))
        .handle::<repo::Add>(call!(node, crate::repo::add))
        .handle::<repo::Remove>(call!(node, crate::repo::remove))
        .handle::<repo::Scan>(call!(node, crate::repo::scan))
        .handle::<rules::Show>(call!(node, crate::rules::show))
        .handle::<rules::Set>(call!(node, crate::rules::set))
        .handle::<property::Set>(call!(node, crate::property::set))
        .handle::<property::Show>(call!(node, crate::property::show))
        .handle::<property::Unset>(call!(node, crate::property::unset))
        .handle::<property::Propose>(call!(node, crate::proposal::propose))
        .handle::<account::Add>(call!(node, crate::account::add))
        .handle::<account::List>(call!(node, crate::account::list, ()));
    let router = clones(decisions(router, &node), &node);
    usages(router, &node)
        .handle::<Discover>(move |()| future::ready(Ok(document.clone())))
        .handle::<Ping>(move |()| future::ready(Ok(PingResult { node_id: node.id })))
}

/// The `usage.*` methods.
fn usages(router: Router, node: &Arc<Node>) -> Router {
    router
        .handle::<usage::Projects>(call!(node, crate::usage::projects))
        .handle::<usage::Tools>(call!(node, crate::usage::tools))
}

/// The `decision.*` methods.
fn decisions(router: Router, node: &Arc<Node>) -> Router {
    router
        .handle::<decision::Add>(call!(node, crate::decision::add))
        .handle::<decision::List>(call!(node, crate::decision::list))
        .handle::<decision::Accept>(call!(node, crate::decision::accept))
        .handle::<decision::Reject>(call!(node, crate::decision::reject))
        .handle::<decision::Supersede>(call!(node, crate::decision::supersede))
        .handle::<decision::Search>(call!(node, crate::search::retry))
}

/// The `clone.*` methods.
fn clones(router: Router, node: &Arc<Node>) -> Router {
    router
        .handle::<clone::Run>(call!(node, crate::clone::run))
        .handle::<clone::List>(call!(node, crate::clone::list, ()))
        .handle::<clone::Show>(call!(node, crate::clone::show))
        .handle::<clone::Send>(call!(node, crate::clone::send))
        .handle::<clone::Stop>(call!(node, crate::clone::stop))
        .handle::<clone::Remove>(call!(node, crate::removal::remove))
        .upgrade::<clone::Attach>(call!(node, crate::clone::attach))
        .handle::<clone::Resize>(call!(node, crate::clone::resize))
        .handle::<clone::Events>(call!(node, crate::clone::events))
        .handle::<clone::Handoff>(call!(node, crate::handoff::last))
}

/// Sends a method's own error with its code, and any other failure as -32603.
fn reply<T, E>(result: anyhow::Result<Result<T, E>>) -> Result<T, HandlerError<E>> {
    match result {
        Ok(reply) => reply.map_err(HandlerError::Method),
        Err(error) => Err(HandlerError::Rpc(Error::internal(format!("{error:#}")))),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use cloneyard_api::system::Ping;
    use cloneyard_rpc::Client;
    use cloneyard_store::NewRepo;
    use tempfile::TempDir;
    use tokio::io::{DuplexStream, ReadHalf, WriteHalf, duplex, split};

    use super::router;
    use crate::node::Node;
    use crate::sandbox::Sandboxing;

    pub(crate) type TestClient = Client<ReadHalf<DuplexStream>, WriteHalf<DuplexStream>>;

    pub(crate) async fn open_node(dir: &TempDir) -> Arc<Node> {
        let runtime_dir = dir.path().join("run");
        Node::open(
            dir.path(),
            &runtime_dir,
            Sandboxing::On {
                devices: Vec::new(),
                hidden: Vec::new(),
            },
            Vec::new(),
            0,
        )
        .await
        .unwrap()
    }

    pub(crate) fn new_repo(name: &str, path: &str) -> NewRepo {
        NewRepo {
            name: name.to_owned(),
            path: path.to_owned(),
            remote: None,
        }
    }

    pub(crate) fn connect(node: Arc<Node>) -> TestClient {
        let router = router(node);
        let (client, server) = duplex(64 * 1024);
        tokio::spawn(async move {
            let (reader, writer) = split(server);
            cloneyard_rpc::serve(&router, reader, writer).await
        });
        let (reader, writer) = split(client);
        Client::new(reader, writer)
    }

    #[tokio::test]
    async fn serves_exactly_the_methods_in_the_document() {
        let dir = TempDir::new().unwrap();
        let mut documented: Vec<String> = cloneyard_api::document()
            .methods
            .into_iter()
            .map(|method| method.name)
            .collect();
        documented.sort_unstable();

        assert_eq!(router(open_node(&dir).await).methods(), documented);
    }

    #[tokio::test]
    async fn answers_ping_with_the_id_of_the_node() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;

        let ping = connect(Arc::clone(&node))
            .request::<Ping>(())
            .await
            .unwrap();

        assert_eq!(ping.node_id, node.id);
    }
}
