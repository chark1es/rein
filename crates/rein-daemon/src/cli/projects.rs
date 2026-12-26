//! `reind project list|add|rename|remove`.

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::Subcommand;
use rein_protocol::{ClientRequest, Project, ProjectSource, ResponseBody};
use serde_json::json;

use super::client::{Client, unexpected};
use super::output;
use crate::config::Config;

/// Project subcommands.
#[derive(Clone, Debug, Subcommand)]
pub enum ProjectCommand {
    /// List the projects on this computer.
    List,
    /// Add an existing folder as a project.
    Add {
        /// The folder.
        path: PathBuf,
        /// The project's name (default: the folder's).
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
    },
    /// Rename a project. Its folder keeps its name.
    Rename {
        /// The project's id, folder or name.
        project: String,
        /// The new name.
        name: String,
    },
    /// Remove a project from rein. Its folder and threads stay.
    Remove {
        /// The project's id, folder or name.
        project: String,
    },
}

/// The one project `named` means: by id, else by folder, else by name.
fn find<'a>(projects: &'a [Project], named: &str) -> Result<&'a Project> {
    if let Some(project) = projects.iter().find(|project| project.id == named) {
        return Ok(project);
    }
    // A name that happens to be a folder here is only a folder if it is one
    // of the projects'.
    let folder = super::threads::folder(std::path::Path::new(named)).ok();
    if let Some(project) = projects
        .iter()
        .find(|project| project.path == named || Some(&project.path) == folder.as_ref())
    {
        return Ok(project);
    }
    let mut same = projects.iter().filter(|project| project.name == named);
    match (same.next(), same.next()) {
        (Some(project), None) => Ok(project),
        (Some(_), Some(_)) => bail!(
            "more than one project is named {named}. Use its id or folder; `reind project list` shows them."
        ),
        (None, _) => bail!("no project is {named}. `reind project list` shows them."),
    }
}

fn row(project: &Project) -> String {
    let mut text = format!(
        "{}  {}\n    {}",
        output::line(&project.id, 80),
        output::line(&project.name, 80),
        output::line(&project.path, 300)
    );
    if let Some(repo) = &project.repo {
        text.push_str(&format!(" · {}", output::line(repo, 200)));
    }
    text
}

async fn list(client: &mut Client) -> Result<Vec<Project>> {
    let host = client.host.clone();
    match client.request(ClientRequest::ListProjects { host }).await? {
        ResponseBody::Projects { projects } => Ok(projects),
        _ => Err(unexpected()),
    }
}

/// The project an answer carries.
fn answered(answer: ResponseBody) -> Result<Project> {
    match answer {
        ResponseBody::Project { project } => Ok(project),
        _ => Err(unexpected()),
    }
}

/// Runs one project subcommand and returns what to print.
pub(super) async fn run(config: &Config, command: ProjectCommand, json: bool) -> Result<String> {
    // A relative path means a folder from here, not from where reind runs.
    let folder = match &command {
        ProjectCommand::Add { path, .. } => Some(super::threads::folder(path)?),
        _ => None,
    };
    let mut client = Client::connect(config).await?;
    let host = client.host.clone();
    let (done, project) = match command {
        ProjectCommand::List => {
            let projects = list(&mut client).await?;
            client.close().await;
            return if json {
                output::json(&json!({"projects": projects}))
            } else if projects.is_empty() {
                Ok("No projects yet. Add one with: reind project add PATH".into())
            } else {
                Ok(projects.iter().map(row).collect::<Vec<_>>().join("\n"))
            };
        }
        ProjectCommand::Add { name, .. } => {
            let source = ProjectSource::Existing {
                path: folder.unwrap_or_default(),
            };
            let answer = client
                .request(ClientRequest::AddProject { host, source, name })
                .await?;
            ("Added", answered(answer)?)
        }
        ProjectCommand::Rename { project, name } => {
            let projects = list(&mut client).await?;
            let project_id = find(&projects, &project)?.id.clone();
            let answer = client
                .request(ClientRequest::RenameProject {
                    host,
                    project_id,
                    name,
                })
                .await?;
            ("Renamed", answered(answer)?)
        }
        ProjectCommand::Remove { project } => {
            let projects = list(&mut client).await?;
            let project = find(&projects, &project)?.clone();
            client
                .request(ClientRequest::RemoveProject {
                    host,
                    project_id: project.id.clone(),
                })
                .await?;
            ("Removed", project)
        }
    };
    client.close().await;
    if json {
        return output::json(&json!({"project": project}));
    }
    let mut text = format!("{done} {}", row(&project));
    if done == "Removed" {
        text.push_str("\nIts folder and threads are still here.");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use rein_protocol::HostId;

    use super::*;

    fn project(id: &str, path: &str, name: &str) -> Project {
        Project {
            id: id.into(),
            host: HostId::new("host"),
            path: path.into(),
            created_at: "2026-12-01T10:00:00Z".parse().unwrap(),
            name: name.into(),
            git: true,
            repo: None,
        }
    }

    #[test]
    fn a_project_is_found_by_id_folder_or_its_only_name() {
        let projects = [
            project("p1", "/no-such/api", "api"),
            project("p2", "/no-such/web", "web"),
            project("p3", "/no-such/old/web", "web"),
        ];
        let id = |named: &str| find(&projects, named).map(|project| project.id.clone());
        assert_eq!(id("p2").unwrap(), "p2");
        assert_eq!(id("/no-such/old/web").unwrap(), "p3");
        assert_eq!(id("api").unwrap(), "p1");
        assert!(id("web").unwrap_err().to_string().contains("more than one"));
        assert!(id("nothing").is_err());
    }
}
