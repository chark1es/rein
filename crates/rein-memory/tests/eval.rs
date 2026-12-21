//! The retrieval eval (ADR-241, DESIGN §3.5).
//!
//! About 215 notes across three projects, a monorepo, a five-note project
//! and the person's global notes (`tests/eval/memories.jsonl`), and 150
//! labelled queries plus 10 missing-file guard cases
//! (`tests/eval/queries.jsonl`). The fixtures are test data only; no
//! production code reads them.
//!
//! Tool mode is measured by recall@5 and MRR per query type; Inject mode by
//! injection precision (injected notes labelled relevant), the share of
//! off-topic prompts that inject anything, and mean injected tokens. The
//! thresholds are the design's; `RELEVANT_TIER_DEFAULT_ON` and
//! `TITLE_INDEX_DEFAULT_ON` point here. Run with `--nocapture` to see the
//! per-type table.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rein_memory::budget::RELEVANT_MAX_TOKENS;
use rein_memory::retrieve::{
    self, QueryContext, RELEVANT_TIER_DEFAULT_ON, TITLE_INDEX_DEFAULT_ON, assemble,
    index_line_tokens,
};
use rein_memory::store::NewMemory;
use rein_memory::{Access, Actor, MemoryStore, ScopeSet};
use rein_protocol::{
    HarnessKind, MemoryFilter, MemoryId, MemoryKind, MemoryOrigin, MemoryScopeKind, MemoryStatus,
    ThreadId,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Note {
    key: String,
    scope: String,
    project: Option<String>,
    kind: String,
    title: String,
    body: String,
    origin: String,
    pinned: bool,
    accepted: bool,
}

#[derive(Deserialize)]
struct Query {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    project: String,
    text: String,
    relevant: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    access: Option<String>,
    /// `long` for the realistic multi-sentence prompts.
    #[serde(default)]
    slice: Option<String>,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    inject: Vec<String>,
    #[serde(default)]
    not_inject: Vec<String>,
    #[serde(default)]
    flagged: Vec<String>,
    #[serde(default)]
    cleared: Vec<String>,
}

fn read_jsonl<T: for<'de> Deserialize<'de>>(name: &str) -> Vec<T> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/eval")
        .join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{line}: {error}")))
        .collect()
}

fn project_key(project: &str) -> String {
    format!("git:eval-{project}")
}

fn access(query: &Query) -> Access {
    Access::Scoped(ScopeSet {
        global: query.access.as_deref() != Some("project"),
        project: Some(project_key(&query.project)),
        aliases: Vec::new(),
        threads: Vec::new(),
    })
}

async fn load(store: &MemoryStore) -> (HashMap<String, MemoryId>, HashMap<MemoryId, String>) {
    let mut by_key = HashMap::new();
    let mut by_id = HashMap::new();
    for note in read_jsonl::<Note>("memories.jsonl") {
        let (scope_kind, scope_id) = match note.scope.as_str() {
            "global" => (MemoryScopeKind::Global, "global".to_owned()),
            _ => (
                MemoryScopeKind::Project,
                project_key(
                    note.project
                        .as_deref()
                        .expect("a project note names its project"),
                ),
            ),
        };
        let person = note.origin == "person";
        let memory = store
            .insert(
                NewMemory {
                    kind: MemoryKind::parse(&note.kind),
                    scope_kind,
                    scope_id,
                    title: note.title,
                    body: note.body,
                    details: None,
                    tags: Vec::new(),
                    origin: if person {
                        MemoryOrigin::UserAuthored
                    } else {
                        MemoryOrigin::AgentProposed
                    },
                    status: MemoryStatus::Active,
                    pinned: note.pinned,
                    accepted: note.accepted || person,
                    local_only: false,
                    external_ctx: false,
                    origin_model: None,
                    proposal: None,
                    source_harness: (!person).then_some(HarnessKind::ClaudeCode),
                    source_thread_id: (!person).then(|| ThreadId::new("th_eval")),
                    source_turn_id: None,
                    expires_at: None,
                },
                &Actor::User,
                "eval fixture",
            )
            .await
            .expect("an eval note");
        by_id.insert(memory.id.clone(), note.key.clone());
        by_key.insert(note.key, memory.id);
    }
    (by_key, by_id)
}

#[derive(Default)]
struct Row {
    queries: usize,
    labelled: usize,
    recall: f64,
    mrr: f64,
    injected: usize,
    injected_relevant: usize,
    prompts_injecting: usize,
    /// Labelled prompts that injected at least one relevant note.
    hits: usize,
    tokens: u64,
}

fn row_of<'a>(
    rows: &'a HashMap<(&'static str, &'static str), Row>,
    slice: &'static str,
    kind: &'static str,
) -> &'a Row {
    rows.get(&(slice, kind)).unwrap_or(&EMPTY)
}

static EMPTY: Row = Row {
    queries: 0,
    labelled: 0,
    recall: 0.0,
    mrr: 0.0,
    injected: 0,
    injected_relevant: 0,
    prompts_injecting: 0,
    hits: 0,
    tokens: 0,
};

#[tokio::test]
async fn retrieval_meets_the_design_thresholds() {
    let dir = tempfile::tempdir().unwrap();
    let store = MemoryStore::open(dir.path().join("memory.db"))
        .await
        .unwrap();
    let (by_key, by_id) = load(&store).await;
    let queries = read_jsonl::<Query>("queries.jsonl");
    let types = [
        "identifier",
        "path",
        "error",
        "concept",
        "paraphrase",
        "offtopic",
    ];
    // Keyed by (slice, type); the slice is "short" or "long".
    let mut rows: HashMap<(&'static str, &'static str), Row> = HashMap::new();
    let mut misses: Vec<String> = Vec::new();
    let mut wrong: Vec<String> = Vec::new();

    for query in queries.iter().filter(|query| query.kind != "guard") {
        for key in &query.relevant {
            assert!(by_key.contains_key(key), "{}: unknown note {key}", query.id);
        }
        let access = access(query);
        let relevant: HashSet<&str> = query.relevant.iter().map(String::as_str).collect();
        let kind = types
            .iter()
            .find(|t| **t == query.kind)
            .copied()
            .unwrap_or("?");
        let slice = if query.slice.as_deref() == Some("long") {
            "long"
        } else {
            "short"
        };
        let row = rows.entry((slice, kind)).or_default();
        row.queries += 1;

        // Tool mode: recall@5 and reciprocal rank.
        let hits = retrieve::search(&store, &access, &query.text, &MemoryFilter::default(), 5)
            .await
            .unwrap();
        let keys: Vec<&str> = hits
            .iter()
            .map(|hit| by_id[&hit.memory.id].as_str())
            .collect();
        if !relevant.is_empty() {
            row.labelled += 1;
            let found = keys.iter().filter(|key| relevant.contains(*key)).count();
            row.recall += found as f64 / relevant.len() as f64;
            if let Some(rank) = keys.iter().position(|key| relevant.contains(*key)) {
                row.mrr += 1.0 / (rank as f64 + 1.0);
            }
            if found == 0 {
                misses.push(format!(
                    "{} [{}] {:?} → {:?}",
                    query.id, query.kind, query.text, keys
                ));
            }
        }

        // Inject mode: what the relevant tier would carry.
        let context = QueryContext {
            cwd_rel: query.cwd.as_deref(),
            ..QueryContext::inject(&query.text)
        };
        let injected = retrieve::retrieve(&store, &access, &context, &MemoryFilter::default(), 20)
            .await
            .unwrap();
        let injected_keys: Vec<&str> = injected
            .iter()
            .map(|hit| by_id[&hit.memory.id].as_str())
            .collect();
        row.injected += injected.len();
        row.injected_relevant += injected_keys
            .iter()
            .filter(|key| relevant.contains(*key))
            .count();
        if !injected.is_empty() {
            row.prompts_injecting += 1;
        }
        if injected_keys.iter().any(|key| relevant.contains(key)) {
            row.hits += 1;
        }
        for key in injected_keys.iter().filter(|key| !relevant.contains(*key)) {
            wrong.push(format!(
                "{} [{}] {:?} injected {key}",
                query.id, query.kind, query.text
            ));
        }
        let assembly = assemble(
            Vec::new(),
            injected,
            &HashSet::new(),
            0,
            RELEVANT_MAX_TOKENS,
        );
        row.tokens += assembly
            .chosen
            .iter()
            .map(|item| u64::from(item.tokens))
            .sum::<u64>();
    }

    // The title index, as if every prompt began a session.
    let mut index_tokens: HashMap<String, u64> = HashMap::new();
    for project in ["rein", "orbit", "ledger", "mono", "tiny", "cli"] {
        let probe = Query {
            id: String::new(),
            kind: String::new(),
            project: project.into(),
            text: String::new(),
            relevant: Vec::new(),
            cwd: None,
            access: None,
            slice: None,
            files: Vec::new(),
            inject: Vec::new(),
            not_inject: Vec::new(),
            flagged: Vec::new(),
            cleared: Vec::new(),
        };
        // The production selector (the bundle's), so the measured tokens
        // are what ships.
        let index = retrieve::title_index(&store, &access(&probe), &HashSet::new())
            .await
            .unwrap();
        index_tokens.insert(
            project.into(),
            index.iter().map(|m| u64::from(index_line_tokens(m))).sum(),
        );
    }

    // ----- the table --------------------------------------------------------------
    // Precision counts every injected note, including the person's own
    // notes; in a real session those already went in the core tier and
    // would be skipped, so the figure is a little pessimistic.
    let per = |value: f64, n: usize| if n == 0 { 0.0 } else { value / n as f64 };
    let mut table = String::from(
        "\nslice type        n  recall@5   MRR  inject-hit  injected  relevant  prompts-injecting  tokens/prompt\n",
    );
    let mut all = Row::default();
    for slice in ["short", "long"] {
        for kind in types {
            let Some(row) = rows.get(&(slice, kind)) else {
                continue;
            };
            table.push_str(&format!(
                "{slice:<5} {kind:<10} {:>3}    {:>5.2}  {:>5.2}      {:>5.2}    {:>6}    {:>6}   {:>16}       {:>8.1}\n",
                row.queries,
                per(row.recall, row.labelled),
                per(row.mrr, row.labelled),
                per(row.hits as f64, row.labelled),
                row.injected,
                row.injected_relevant,
                row.prompts_injecting,
                per(row.tokens as f64, row.queries),
            ));
            all.queries += row.queries;
            all.injected += row.injected;
            all.injected_relevant += row.injected_relevant;
            all.tokens += row.tokens;
        }
    }
    let short = |kind: &'static str| row_of(&rows, "short", kind);
    let long = |kind: &'static str| row_of(&rows, "long", kind);
    let recall = |kind: &'static str| per(short(kind).recall, short(kind).labelled);
    let id_path_recall = per(
        short("identifier").recall + short("path").recall,
        short("identifier").labelled + short("path").labelled,
    );
    let hit_rate = |slice: &'static str| {
        let kinds = ["identifier", "path", "error"];
        per(
            kinds
                .iter()
                .map(|kind| row_of(&rows, slice, kind).hits as f64)
                .sum(),
            kinds
                .iter()
                .map(|kind| row_of(&rows, slice, kind).labelled)
                .sum(),
        )
    };
    let short_hits = hit_rate("short");
    let long_hits = hit_rate("long");
    let long_concept_hits = per(long("concept").hits as f64, long("concept").labelled);
    let precision = all.injected_relevant as f64 / all.injected.max(1) as f64;
    let false_injection = per(
        short("offtopic").prompts_injecting as f64,
        short("offtopic").queries,
    );
    let long_false_injection = per(
        long("offtopic").prompts_injecting as f64,
        long("offtopic").queries,
    );
    let mean_tokens = all.tokens as f64 / all.queries.max(1) as f64;
    let mean_index: f64 = {
        let counted: Vec<u64> = queries
            .iter()
            .filter(|query| query.kind != "guard")
            .map(|query| index_tokens[&query.project])
            .collect();
        counted.iter().sum::<u64>() as f64 / counted.len().max(1) as f64
    };
    table.push_str(&format!(
        "\nidentifier+path recall@5 {id_path_recall:.2} (≥ 0.90)   error {:.2} (≥ 0.85)   concept {:.2} (≥ 0.60)\n\
         identifier+path+error inject-hit {short_hits:.2} short, {long_hits:.2} long (≥ 0.80)   long concept {long_concept_hits:.2}\n\
         injection precision {precision:.2} (≥ 0.80)   off-topic false injection {:.0} % short, {:.0} % long (≤ 10 %)\n\
         mean injected tokens {mean_tokens:.0} relevant + {mean_index:.0} title index (≤ 400)\n\
         embeddings gate (future): concept+paraphrase recall@5 {:.2} (< 0.70 opens it)\n",
        recall("error"),
        recall("concept"),
        false_injection * 100.0,
        long_false_injection * 100.0,
        per(
            short("concept").recall + short("paraphrase").recall,
            short("concept").labelled + short("paraphrase").labelled,
        ),
    ));
    table.push_str("\nTool-mode misses (no relevant note in the top 5):\n");
    for miss in &misses {
        table.push_str(&format!("  {miss}\n"));
    }
    table.push_str("\nInjected but not labelled relevant:\n");
    for line in &wrong {
        table.push_str(&format!("  {line}\n"));
    }
    eprintln!("{table}");

    // ----- the guard cases ------------------------------------------------------------
    let workspace = tempfile::tempdir().unwrap();
    for case in queries.iter().filter(|query| query.kind == "guard") {
        for file in &case.files {
            let path = workspace.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
        }
        let context = QueryContext {
            workspace_root: Some(workspace.path()),
            ..QueryContext::inject(&case.text)
        };
        let injected = retrieve::retrieve(
            &store,
            &access(case),
            &context,
            &MemoryFilter::default(),
            20,
        )
        .await
        .unwrap();
        let keys: HashSet<&str> = injected
            .iter()
            .map(|hit| by_id[&hit.memory.id].as_str())
            .collect();
        for key in &case.inject {
            assert!(
                keys.contains(key.as_str()),
                "{} {:?}: {key} not injected ({keys:?})",
                case.id,
                case.text
            );
        }
        for key in &case.not_inject {
            assert!(
                !keys.contains(key.as_str()),
                "{} {:?}: {key} injected",
                case.id,
                case.text
            );
        }
        for (keys, flagged) in [(&case.flagged, true), (&case.cleared, false)] {
            for key in keys {
                let memory = store
                    .get(&by_key[key], &Access::Everything)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    memory.files_missing_at.is_some(),
                    flagged,
                    "{} {key}",
                    case.id
                );
            }
        }
    }
    // Global, pinned and ineligible-path notes are never flagged.
    for key in [
        "rg-secrets",
        "g-tokens-css",
        "rg-binary",
        "rg-etc",
        "rg-glob",
        "rg-node-modules",
        "rg-dotdot",
    ] {
        let memory = store
            .get(&by_key[key], &Access::Everything)
            .await
            .unwrap()
            .unwrap();
        assert!(memory.files_missing_at.is_none(), "{key} was stat'ed");
    }

    // ----- the thresholds --------------------------------------------------------------
    assert!(
        id_path_recall >= 0.90,
        "identifier+path recall@5 {id_path_recall:.2}{table}"
    );
    assert!(
        recall("error") >= 0.85,
        "error recall@5 {:.2}{table}",
        recall("error")
    );
    assert!(
        recall("concept") >= 0.60,
        "concept recall@5 {:.2}{table}",
        recall("concept")
    );
    // DL-23: below 0.80, RELEVANT_TIER_DEFAULT_ON must be turned off.
    assert!(
        !RELEVANT_TIER_DEFAULT_ON || precision >= 0.80,
        "injection precision {precision:.2}: turn RELEVANT_TIER_DEFAULT_ON off{table}"
    );
    assert!(
        !RELEVANT_TIER_DEFAULT_ON || false_injection <= 0.10,
        "off-topic false injection {false_injection:.2}{table}"
    );
    assert!(
        !RELEVANT_TIER_DEFAULT_ON || long_false_injection <= 0.10,
        "long off-topic false injection {long_false_injection:.2}{table}"
    );
    // A gate that never injects would pass everything above: the right note
    // has to reach identifier, path and error prompts, short and long.
    assert!(
        short_hits >= 0.80,
        "identifier+path+error inject-hit {short_hits:.2}{table}"
    );
    assert!(
        long_hits >= 0.80,
        "long-prompt identifier+path+error inject-hit {long_hits:.2}{table}"
    );
    assert!(
        mean_tokens <= 400.0,
        "mean injected tokens {mean_tokens:.0}{table}"
    );
    // DL-24 (r3 A note 4): the title index stays on only while it fits too.
    assert!(
        !TITLE_INDEX_DEFAULT_ON || mean_tokens + mean_index <= 400.0,
        "mean injected tokens with the title index {:.0}: turn TITLE_INDEX_DEFAULT_ON off{table}",
        mean_tokens + mean_index
    );
}
