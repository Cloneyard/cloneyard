use std::future;
use std::sync::Arc;

use cloneyard_api::rpc::Discover;
use cloneyard_api::system::{Ping, PingResult, Version, VersionResult};
use cloneyard_api::{account, clone, decision, project, property, repo, rules, usage};
use cloneyard_rpc::{Error, HandlerError, Router};

use crate::node::Node;

pub(crate) fn router(node: Arc<Node>) -> Router {
    let document = cloneyard_api::document();
    let node_id = node.id;
    let router = Router::new()
        .handle::<Ping>(move |()| future::ready(Ok(PingResult { node_id })))
        .handle::<Version>(|()| async {
            Ok(VersionResult {
                version: env!("CARGO_PKG_VERSION").to_owned(),
            })
        })
        .handle::<project::Add>({
            let node = Arc::clone(&node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::project::add(&node, params).await) }
            }
        })
        .handle::<project::List>({
            let node = Arc::clone(&node);
            move |()| {
                let node = Arc::clone(&node);
                async move { reply(crate::project::list(&node).await.map(Ok)) }
            }
        })
        .handle::<repo::Add>({
            let node = Arc::clone(&node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::repo::add(&node, params).await) }
            }
        })
        .handle::<repo::Scan>({
            let node = Arc::clone(&node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::repo::scan(&node, params).await) }
            }
        })
        .handle::<rules::Show>({
            let node = Arc::clone(&node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::rules::show(&node, params).await) }
            }
        })
        .handle::<rules::Set>({
            let node = Arc::clone(&node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::rules::set(&node, params).await) }
            }
        })
        .handle::<property::Set>({
            let node = Arc::clone(&node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::property::set(&node, params).await) }
            }
        })
        .handle::<property::Show>({
            let node = Arc::clone(&node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::property::show(&node, params).await) }
            }
        })
        .handle::<property::Unset>({
            let node = Arc::clone(&node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::property::unset(&node, params).await) }
            }
        })
        .handle::<property::Propose>({
            let node = Arc::clone(&node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::proposal::propose(&node, params).await) }
            }
        })
        .handle::<account::Add>({
            let node = Arc::clone(&node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::account::add(&node, params).await) }
            }
        })
        .handle::<account::List>({
            let node = Arc::clone(&node);
            move |()| {
                let node = Arc::clone(&node);
                async move { reply(crate::account::list(&node).await.map(Ok)) }
            }
        });
    let router = clones(decisions(router, &node), &node);
    usages(router, node).handle::<Discover>(move |()| future::ready(Ok(document.clone())))
}

/// The `usage.*` methods.
fn usages(router: Router, node: Arc<Node>) -> Router {
    router
        .handle::<usage::Projects>({
            let node = Arc::clone(&node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::usage::projects(&node, params).await) }
            }
        })
        .handle::<usage::Tools>(move |params| {
            let node = Arc::clone(&node);
            async move { reply(crate::usage::tools(&node, params).await) }
        })
}

/// The `decision.*` methods.
fn decisions(router: Router, node: &Arc<Node>) -> Router {
    router
        .handle::<decision::Add>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::decision::add(&node, params).await) }
            }
        })
        .handle::<decision::List>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::decision::list(&node, params).await) }
            }
        })
        .handle::<decision::Accept>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::decision::accept(&node, params).await) }
            }
        })
        .handle::<decision::Reject>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::decision::reject(&node, params).await) }
            }
        })
        .handle::<decision::Supersede>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::decision::supersede(&node, params).await) }
            }
        })
        .handle::<decision::Search>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::search::retry(&node, params).await) }
            }
        })
}

/// The `clone.*` methods.
fn clones(router: Router, node: &Arc<Node>) -> Router {
    router
        .handle::<clone::Run>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::clone::run(&node, params).await) }
            }
        })
        .handle::<clone::List>({
            let node = Arc::clone(node);
            move |()| {
                let node = Arc::clone(&node);
                async move { reply(crate::clone::list(&node).await.map(Ok)) }
            }
        })
        .handle::<clone::Show>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::clone::show(&node, params).await) }
            }
        })
        .handle::<clone::Send>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::clone::send(&node, params).await) }
            }
        })
        .handle::<clone::Stop>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::clone::stop(&node, params).await) }
            }
        })
        .upgrade::<clone::Attach>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::clone::attach(&node, params).await) }
            }
        })
        .handle::<clone::Resize>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::clone::resize(&node, params).await) }
            }
        })
        .handle::<clone::Events>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::clone::events(&node, params).await) }
            }
        })
        .handle::<clone::Handoff>({
            let node = Arc::clone(node);
            move |params| {
                let node = Arc::clone(&node);
                async move { reply(crate::handoff::last(&node, params).await) }
            }
        })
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
        Node::open(dir.path(), &runtime_dir, Sandboxing::On, 0)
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
