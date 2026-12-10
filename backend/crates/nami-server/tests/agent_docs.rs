use std::collections::HashSet;
use std::path::{Path, PathBuf};

const AREA_DOCS: [&str; 8] = [
    "engine.md",
    "llm-pipeline.md",
    "data-market.md",
    "api-backend.md",
    "frontend.md",
    "design-system.md",
    "deploy-ops.md",
    "phase-log.md",
];

fn repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut cur = manifest_dir.as_path();
    for _ in 0..5 {
        if cur.join("CLAUDE.md").is_file() && cur.join("AGENTS.md").is_file() {
            return cur.to_path_buf();
        }
        cur = match cur.parent() {
            Some(p) => p,
            None => break,
        };
    }
    panic!("Could not locate repository root containing CLAUDE.md and AGENTS.md");
}

#[test]
fn agent_doc_routers_are_byte_identical() {
    let root = repo_root();
    let claude = std::fs::read(root.join("CLAUDE.md")).expect("read CLAUDE.md");
    let agents = std::fs::read(root.join("AGENTS.md")).expect("read AGENTS.md");
    assert_eq!(
        claude, agents,
        "CLAUDE.md and AGENTS.md must stay byte-identical"
    );
}

#[test]
fn agent_area_docs_all_exist() {
    let docs_dir = repo_root().join("docs").join("agents");
    let present: HashSet<String> = std::fs::read_dir(&docs_dir)
        .expect("read docs/agents")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
        .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(str::to_string))
        .collect();

    let missing: Vec<&str> = AREA_DOCS
        .iter()
        .copied()
        .filter(|name| !present.contains(*name))
        .collect();
    assert!(
        missing.is_empty(),
        "Missing agent area docs in {}: {:?}",
        Path::display(&docs_dir),
        missing
    );
}

#[test]
fn claude_router_links_every_area_doc() {
    let router =
        std::fs::read_to_string(repo_root().join("CLAUDE.md")).expect("read CLAUDE.md text");
    let unlinked: Vec<&str> = AREA_DOCS
        .iter()
        .copied()
        .filter(|name| !router.contains(&format!("docs/agents/{name}")))
        .collect();
    assert!(
        unlinked.is_empty(),
        "CLAUDE.md does not link agent area docs: {unlinked:?}"
    );
}
