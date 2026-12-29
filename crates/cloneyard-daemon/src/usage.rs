use cloneyard_api::usage::{
    ProjectsError, ProjectsParams, ProjectsResult, ToolsError, ToolsParams, ToolsResult,
};
use ulid::Ulid;

use crate::node::Node;

pub(crate) async fn projects(
    node: &Node,
    params: ProjectsParams,
) -> anyhow::Result<Result<ProjectsResult, ProjectsError>> {
    let ProjectsParams { since, project } = params;
    let project_id = match project_id(node, project).await? {
        Ok(project_id) => project_id,
        Err(name) => return Ok(Err(ProjectsError::UnknownProject { name })),
    };
    let projects = node.store.project_usage(node.id, since, project_id).await?;
    Ok(Ok(ProjectsResult { projects }))
}

pub(crate) async fn tools(
    node: &Node,
    params: ToolsParams,
) -> anyhow::Result<Result<ToolsResult, ToolsError>> {
    let ToolsParams { since, project } = params;
    let project_id = match project_id(node, project).await? {
        Ok(project_id) => project_id,
        Err(name) => return Ok(Err(ToolsError::UnknownProject { name })),
    };
    let tools = node.store.tool_usage(node.id, since, project_id).await?;
    Ok(Ok(ToolsResult { tools }))
}

/// The id of the project named `name`, if one is named at all, or the name again when no project has it.
async fn project_id(
    node: &Node,
    name: Option<String>,
) -> anyhow::Result<Result<Option<Ulid>, String>> {
    let Some(name) = name else {
        return Ok(Ok(None));
    };
    let projects = node.store.projects(node.id).await?;
    Ok(match projects.iter().find(|known| known.name == name) {
        Some(project) => Ok(Some(project.id)),
        None => Err(name),
    })
}

#[cfg(test)]
mod tests {
    use cloneyard_api::clone::Usage;
    use cloneyard_api::usage::{
        ProjectUsage, Projects, ProjectsError, ProjectsParams, ProjectsResult, Tools, ToolsError,
        ToolsParams, ToolsResult,
    };
    use cloneyard_rpc::ClientError;
    use cloneyard_store::HandoffEnd;
    use tempfile::TempDir;

    use crate::handoff::tests::end_session;
    use crate::router::tests::{connect, new_repo, open_node};

    #[tokio::test]
    async fn projects_counts_a_failed_handoff_and_names_a_project_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        end_session(&node, &dir, "s1", Some("Add the export.")).await;
        let due = node.store.due_handoff(node.id).await.unwrap().unwrap();
        let used = Usage {
            output_tokens: 950,
            cost_usd_micros: 977,
            ..Usage::default()
        };
        let failed = HandoffEnd::Failed {
            reason: "no answer".to_owned(),
        };
        node.store.end_handoff(due.id, failed, used).await.unwrap();
        let mut client = connect(node);
        let params = |project: Option<&str>| ProjectsParams {
            since: 0,
            project: project.map(str::to_owned),
        };

        let every = client.request::<Projects>(params(None)).await.unwrap();
        let app = client.request::<Projects>(params(Some("app"))).await;
        let web = client.request::<Projects>(params(Some("web"))).await;

        assert_eq!(
            every,
            ProjectsResult {
                projects: vec![ProjectUsage {
                    project: "app".to_owned(),
                    clones: Usage::default(),
                    handoffs: used,
                    decisions: Usage::default(),
                }]
            }
        );
        assert_eq!(app.unwrap(), every);
        assert!(
            matches!(
                &web,
                Err(ClientError::Method(ProjectsError::UnknownProject { name })) if name == "web"
            ),
            "{web:?}"
        );
    }

    #[tokio::test]
    async fn tools_counts_every_project_or_one_and_names_a_project_it_does_not_know() {
        let dir = TempDir::new().unwrap();
        let node = open_node(&dir).await;
        node.store
            .add_project(node.id, "app", Some(new_repo("app", "/code/app")))
            .await
            .unwrap()
            .unwrap();
        let mut client = connect(node);
        let params = |project: Option<&str>| ToolsParams {
            since: 0,
            project: project.map(str::to_owned),
        };

        let every = client.request::<Tools>(params(None)).await.unwrap();
        let app = client.request::<Tools>(params(Some("app"))).await.unwrap();
        let web = client.request::<Tools>(params(Some("web"))).await;

        assert_eq!(every, ToolsResult { tools: Vec::new() });
        assert_eq!(app, every);
        match web {
            Err(ClientError::Method(error)) => assert_eq!(
                error,
                ToolsError::UnknownProject {
                    name: "web".to_owned()
                }
            ),
            other => panic!("expected an error of usage.tools, got {other:?}"),
        }
    }
}
