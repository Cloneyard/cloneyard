use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cloneyard_api::clone::Usage;
use cloneyard_api::usage::{ProjectUsage, Projects, ProjectsParams, ToolUsage, Tools, ToolsParams};
use cloneyard_scan::text::plain;

use crate::connection;
use crate::output::{self, cost, table, tokens};

/// How far back from now to count, such as `30m`, `12h` or `7d`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Period(Duration);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InvalidPeriod(String);

impl fmt::Display for InvalidPeriod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid period {:?}: a period is a number and m, h or d, such as 7d",
            self.0
        )
    }
}

impl std::error::Error for InvalidPeriod {}

impl FromStr for Period {
    type Err = InvalidPeriod;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidPeriod(text.to_owned());
        let unit = text.chars().last().ok_or_else(invalid)?;
        let seconds = match unit {
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return Err(invalid()),
        };
        let number = &text[..text.len() - 1];
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        let count: u64 = number.parse().map_err(|_| invalid())?;
        count
            .checked_mul(seconds)
            .map(|seconds| Self(Duration::from_secs(seconds)))
            .ok_or_else(invalid)
    }
}

/// Prints what each project used in `period` up to now, or `project` alone when given.
pub(crate) fn projects(period: Period, project: Option<String>) -> anyhow::Result<()> {
    let params = ProjectsParams {
        since: start_of(period, SystemTime::now()),
        project,
    };
    let projects =
        connection::with_client(async |client| Ok(client.request::<Projects>(params).await?))?
            .projects;
    for line in project_lines(&projects) {
        output::line(line)?;
    }
    Ok(())
}

/// Prints the tool calls of the clones in `period` up to now, of `project` alone when given.
pub(crate) fn tools(period: Period, project: Option<String>) -> anyhow::Result<()> {
    let params = ToolsParams {
        since: start_of(period, SystemTime::now()),
        project,
    };
    let tools =
        connection::with_client(async |client| Ok(client.request::<Tools>(params).await?))?.tools;
    for line in lines(&tools) {
        output::line(line)?;
    }
    Ok(())
}

/// The start of `period` before `now`, in milliseconds since the Unix epoch.
fn start_of(Period(period): Period, now: SystemTime) -> i64 {
    now.checked_sub(period)
        .and_then(|start| start.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

/// A header, and for each project a line for each of those that used something and one for their total; nothing when none did.
fn project_lines(projects: &[ProjectUsage]) -> Vec<String> {
    let header = ["project", "used by", "in", "out", "cache", "cost"];
    let mut rows = vec![header.map(str::to_owned).to_vec()];
    for project in projects {
        let ProjectUsage {
            project: name,
            clones,
            handoffs,
            decisions,
        } = project;
        let used = [
            ("clones", *clones),
            ("handoffs", *handoffs),
            ("decisions", *decisions),
            ("total", *clones + *handoffs + *decisions),
        ];
        rows.extend(
            used.into_iter()
                .filter(|(_, usage)| *usage != Usage::default())
                .map(|(by, usage)| {
                    vec![
                        plain(name),
                        by.to_owned(),
                        tokens(usage.input_tokens),
                        tokens(usage.output_tokens),
                        tokens(
                            usage
                                .cache_read_tokens
                                .saturating_add(usage.cache_creation_tokens),
                        ),
                        cost(usage.cost_usd_micros),
                    ]
                }),
        );
    }
    if rows.len() == 1 {
        return Vec::new();
    }
    table(&rows, 2..6)
}

/// A header and a line for each tool, or nothing when there are no tools.
fn lines(tools: &[ToolUsage]) -> Vec<String> {
    if tools.is_empty() {
        return Vec::new();
    }
    let header = [
        "tool",
        "calls",
        "avg result",
        "errors",
        "retries",
        "denials",
    ];
    let mut rows = vec![header.map(str::to_owned).to_vec()];
    rows.extend(tools.iter().map(|tool| {
        let label = match (&tool.command, &tool.path) {
            (Some(command), _) => format!("{}({command} …)", tool.tool),
            (None, Some(path)) => format!("{}({path})", tool.tool),
            (None, None) => tool.tool.clone(),
        };
        let average = tool.average_result_tokens.map_or_else(
            || "-".to_owned(),
            |average| format!("{} tok", tokens(average)),
        );
        vec![
            plain(&label),
            tool.calls.to_string(),
            average,
            tool.errors.to_string(),
            tool.retries.to_string(),
            tool.denials.to_string(),
        ]
    }));
    table(&rows, 1..6)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use cloneyard_api::clone::Usage;
    use cloneyard_api::usage::{ProjectUsage, ToolUsage};

    use super::{Period, lines, project_lines, start_of};

    #[test]
    fn a_period_is_a_number_of_minutes_hours_or_days() {
        let periods = ["30m", "12h", "7d", "0d"].map(|text| text.parse::<Period>().unwrap());

        assert_eq!(
            periods,
            [1800, 43_200, 604_800, 0].map(|seconds| Period(Duration::from_secs(seconds)))
        );
    }

    #[test]
    fn a_period_refuses_what_is_not_a_number_and_a_unit() {
        for text in [
            "",
            "d",
            "7",
            "7x",
            "7 d",
            "-7d",
            "+7d",
            "7dd",
            "1.5h",
            "7ż",
            "99999999999999999999d",
        ] {
            let error = text.parse::<Period>().unwrap_err();

            assert_eq!(
                error.to_string(),
                format!("invalid period {text:?}: a period is a number and m, h or d, such as 7d")
            );
        }
    }

    #[test]
    fn a_period_starts_that_long_before_now_and_never_before_the_epoch() {
        let now = UNIX_EPOCH + Duration::from_millis(1_764_000_000_123);

        let starts = [Duration::from_hours(24), Duration::from_secs(u64::MAX)]
            .map(|period| start_of(Period(period), now));

        assert_eq!(starts, [1_763_913_600_123, 0]);
    }

    fn usage(
        tool: &str,
        command: Option<&str>,
        path: Option<&str>,
        average: Option<u64>,
    ) -> ToolUsage {
        ToolUsage {
            tool: tool.to_owned(),
            command: command.map(str::to_owned),
            path: path.map(str::to_owned),
            calls: 41,
            average_result_tokens: average,
            errors: 6,
            retries: 5,
            denials: 0,
        }
    }

    #[test]
    fn a_tool_shows_with_its_command_start_or_path_under_a_header_and_no_size_as_a_dash() {
        let tools = [
            usage("Bash", Some("gh api"), None, Some(11_200)),
            usage("Read", None, Some("README.md"), Some(980)),
            usage("TodoWrite", None, None, None),
        ];

        assert_eq!(
            lines(&tools),
            [
                "tool             calls  avg result  errors  retries  denials",
                "Bash(gh api …)      41   11.2k tok       6        5        0",
                "Read(README.md)     41     980 tok       6        5        0",
                "TodoWrite           41           -       6        5        0",
            ]
        );
    }

    #[test]
    fn a_tool_its_command_and_its_path_show_on_one_line_without_control_characters() {
        let tools = [
            usage("Bash", Some("\u{1b}[31mgh\u{7}"), None, None),
            usage(
                "Read",
                None,
                Some("a\nb\u{1b}]0;planted\u{7}.md"),
                Some(980),
            ),
            usage("\u{1b}[2J\u{7}Task", None, None, None),
        ];

        assert_eq!(
            lines(&tools),
            [
                "tool                      calls  avg result  errors  retries  denials",
                "Bash( [31mgh …)              41           -       6        5        0",
                "Read(a b ]0;planted .md)     41     980 tok       6        5        0",
                "[2J Task                     41           -       6        5        0",
            ]
        );
    }

    #[test]
    fn each_project_shows_what_used_something_in_it_and_its_total() {
        let used = |input_tokens, output_tokens, cache_read_tokens, cost_usd_micros| Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens: 400,
            cost_usd_micros,
        };
        let projects = [
            ProjectUsage {
                project: "app".to_owned(),
                clones: used(1_200, 842, 61_000, 41_500),
                handoffs: used(9_100, 410, 8_200, 2_800),
                decisions: used(27_100, 1_132, 27_118, 8_781),
            },
            ProjectUsage {
                project: "web".to_owned(),
                clones: Usage::default(),
                handoffs: used(12, 950, 8_084, 977),
                decisions: Usage::default(),
            },
            ProjectUsage {
                project: "idle".to_owned(),
                clones: Usage::default(),
                handoffs: Usage::default(),
                decisions: Usage::default(),
            },
        ];

        assert_eq!(
            project_lines(&projects),
            [
                "project  used by       in   out  cache     cost",
                "app      clones      1.2k   842  61.4k  $0.0415",
                "app      handoffs    9.1k   410   8.6k  $0.0028",
                "app      decisions  27.1k  1.1k  27.5k  $0.0088",
                "app      total      37.4k  2.4k  97.5k  $0.0531",
                "web      handoffs      12   950   8.5k  $0.0010",
                "web      total         12   950   8.5k  $0.0010",
            ]
        );
        assert_eq!(project_lines(&projects[2..]), Vec::<String>::new());
    }

    #[test]
    fn a_projects_usage_adds_up_to_the_largest_number_at_most() {
        let most = Usage {
            cache_read_tokens: u64::MAX,
            cache_creation_tokens: u64::MAX,
            ..Usage::default()
        };
        let project = ProjectUsage {
            project: "app".to_owned(),
            clones: most,
            handoffs: most,
            decisions: Usage::default(),
        };

        assert_eq!(
            project_lines(&[project]),
            [
                "project  used by   in  out              cache     cost",
                "app      clones     0    0  18446744073709.5M  $0.0000",
                "app      handoffs   0    0  18446744073709.5M  $0.0000",
                "app      total      0    0  18446744073709.5M  $0.0000",
            ]
        );
    }

    #[test]
    fn no_tools_print_no_header() {
        assert_eq!(lines(&[]), Vec::<String>::new());
    }
}
