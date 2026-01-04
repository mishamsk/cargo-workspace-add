use clap::Parser;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use toml::{Table, Value};

#[derive(Parser)]
#[command(name = "cargo", bin_name = "cargo")]
enum Cargo {
    Wadd(Args),
}

#[derive(clap::Args)]
struct Args {
    /// Crate names to add (supports @version syntax)
    #[arg(required = true, num_args = 1..)]
    crates: Vec<String>,

    /// Features to enable
    #[arg(short = 'F', long = "features", value_delimiter = ',')]
    features: Option<Vec<String>>,

    /// Ignored: workspace dependencies cannot be dev dependencies
    #[arg(long = "dev")]
    dev: bool,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let Cargo::Wadd(args) = Cargo::parse();

    if args.dev {
        eprintln!("warning: --dev ignored (workspace has no dev-deps)");
    }

    // Extract crate names (strip @version if present)
    let crate_names: Vec<&str> = args.crates.iter().map(|s| crate_name(s)).collect();

    // Find workspace root
    let workspace_root = find_workspace_root()?;
    let workspace_toml_path = workspace_root.join("Cargo.toml");
    let workspace_content = std::fs::read_to_string(&workspace_toml_path)
        .map_err(|e| format!("failed to read workspace Cargo.toml: {e}"))?;

    // Parse workspace
    let workspace_doc: Table = toml::from_str(&workspace_content)
        .map_err(|e| format!("failed to parse workspace Cargo.toml: {e}"))?;

    // Check for duplicates in workspace.dependencies
    let existing_ws_deps = workspace_doc
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(|d| d.as_table());

    let mut crates_to_add: Vec<&String> = Vec::new();
    for (crate_spec, crate_name) in args.crates.iter().zip(crate_names.iter()) {
        if let Some(ws_deps) = existing_ws_deps {
            if ws_deps.contains_key(*crate_name) {
                eprintln!("skipping {crate_name}: already in workspace.dependencies");
                continue;
            }
        }
        crates_to_add.push(crate_spec);
    }

    if crates_to_add.is_empty() {
        println!("No new dependencies to add");
        return Ok(());
    }

    // Get crate names for the filtered list
    let crate_names_to_add: Vec<&str> = crates_to_add.iter().map(|s| crate_name(s)).collect();

    // Find a member that doesn't have any of the crates as direct deps
    let member_path = find_suitable_member(&workspace_root, &workspace_doc, &crate_names_to_add)?;
    let member_toml_path = member_path.join("Cargo.toml");

    // Save original member Cargo.toml
    let original_content = std::fs::read_to_string(&member_toml_path)
        .map_err(|e| format!("failed to read member Cargo.toml: {e}"))?;

    // Build cargo add command
    let mut cmd = Command::new("cargo");
    cmd.arg("add");
    cmd.arg("--manifest-path");
    cmd.arg(&member_toml_path);

    for crate_spec in &crates_to_add {
        cmd.arg(crate_spec);
    }

    if let Some(ref features) = args.features {
        cmd.arg("--features");
        cmd.arg(features.join(","));
    }

    // Run cargo add
    let output = cmd.output().map_err(|e| format!("failed to run cargo add: {e}"))?;

    if !output.status.success() {
        // Restore before returning error
        let _ = std::fs::write(&member_toml_path, &original_content);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("cargo add failed: {stderr}"));
    }

    // Read modified member Cargo.toml
    let modified_content = std::fs::read_to_string(&member_toml_path)
        .map_err(|e| format!("failed to read modified member Cargo.toml: {e}"))?;

    // Restore original member Cargo.toml
    std::fs::write(&member_toml_path, &original_content)
        .map_err(|e| format!("failed to restore member Cargo.toml: {e}"))?;

    // Diff dependencies
    let added_deps = diff_dependencies(&original_content, &modified_content)?;

    if added_deps.is_empty() {
        println!("No new dependencies to add");
        return Ok(());
    }

    // Generate lines for new deps
    let new_lines = generate_dep_lines(&added_deps);

    // Append to workspace.dependencies
    append_to_workspace_deps(&workspace_toml_path, &workspace_content, &new_lines)?;

    for (name, _) in &added_deps {
        println!("Added {name} to workspace.dependencies");
    }

    Ok(())
}

fn find_workspace_root() -> Result<PathBuf, String> {
    let mut dir = std::env::current_dir().map_err(|e| format!("failed to get cwd: {e}"))?;

    loop {
        let cargo_toml = dir.join("Cargo.toml");
        if cargo_toml.exists() {
            let content = std::fs::read_to_string(&cargo_toml)
                .map_err(|e| format!("failed to read {}: {e}", cargo_toml.display()))?;
            let doc: Table = toml::from_str(&content)
                .map_err(|e| format!("failed to parse {}: {e}", cargo_toml.display()))?;

            if doc.contains_key("workspace") {
                return Ok(dir);
            }
        }

        dir = dir
            .parent()
            .ok_or_else(|| "not in a cargo workspace".to_string())?
            .to_path_buf();
    }
}

fn crate_name(spec: &str) -> &str {
    spec.split('@').next().unwrap_or(spec)
}

fn find_suitable_member(
    workspace_root: &Path,
    doc: &Table,
    crate_names: &[&str],
) -> Result<PathBuf, String> {
    let members = doc
        .get("workspace")
        .and_then(|w| w.get("members"))
        .and_then(|m| m.as_array())
        .ok_or_else(|| "workspace has no members".to_string())?;

    for member in members {
        let pattern = member
            .as_str()
            .ok_or_else(|| "invalid member entry".to_string())?;

        let full_pattern = workspace_root.join(pattern);
        let pattern_str = full_pattern.to_string_lossy();

        // Handle glob patterns
        let paths: Vec<PathBuf> = if pattern_str.contains('*') {
            glob::glob(&pattern_str)
                .map_err(|e| format!("invalid glob pattern: {e}"))?
                .filter_map(|e| e.ok())
                .filter(|p| p.join("Cargo.toml").exists())
                .collect()
        } else if full_pattern.join("Cargo.toml").exists() {
            vec![full_pattern]
        } else {
            vec![]
        };

        for path in paths {
            if !member_has_any_dep(&path, crate_names)? {
                return Ok(path);
            }
        }
    }

    Err("no suitable member found (all members have one of the crates as direct dependency)".to_string())
}

fn member_has_any_dep(member_path: &Path, crate_names: &[&str]) -> Result<bool, String> {
    let cargo_toml = member_path.join("Cargo.toml");
    let content = std::fs::read_to_string(&cargo_toml)
        .map_err(|e| format!("failed to read {}: {e}", cargo_toml.display()))?;
    let doc: Table = toml::from_str(&content)
        .map_err(|e| format!("failed to parse {}: {e}", cargo_toml.display()))?;

    let deps = doc
        .get("dependencies")
        .and_then(|d| d.as_table());

    if let Some(deps) = deps {
        for name in crate_names {
            if deps.contains_key(*name) {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

fn diff_dependencies(
    original: &str,
    modified: &str,
) -> Result<BTreeMap<String, Value>, String> {
    let orig_doc: Table = toml::from_str(original)
        .map_err(|e| format!("failed to parse original: {e}"))?;
    let mod_doc: Table = toml::from_str(modified)
        .map_err(|e| format!("failed to parse modified: {e}"))?;

    let orig_deps = orig_doc
        .get("dependencies")
        .and_then(|d| d.as_table())
        .cloned()
        .unwrap_or_default();

    let mod_deps = mod_doc
        .get("dependencies")
        .and_then(|d| d.as_table())
        .ok_or_else(|| "no dependencies in modified Cargo.toml".to_string())?;

    let mut added = BTreeMap::new();
    for (name, value) in mod_deps {
        if !orig_deps.contains_key(name) {
            added.insert(name.clone(), value.clone());
        }
    }

    Ok(added)
}

fn generate_dep_lines(deps: &BTreeMap<String, Value>) -> String {
    let mut lines = String::new();

    for (name, value) in deps {
        let line = match value {
            Value::String(version) => format!("{name} = \"{version}\"\n"),
            Value::Table(table) => {
                let mut parts = Vec::new();

                if let Some(Value::String(v)) = table.get("version") {
                    parts.push(format!("version = \"{v}\""));
                }
                if let Some(Value::Array(features)) = table.get("features") {
                    let feat_strs: Vec<String> = features
                        .iter()
                        .filter_map(|f| f.as_str().map(|s| format!("\"{s}\"")))
                        .collect();
                    if !feat_strs.is_empty() {
                        parts.push(format!("features = [{}]", feat_strs.join(", ")));
                    }
                }

                format!("{name} = {{ {} }}\n", parts.join(", "))
            }
            _ => continue,
        };
        lines.push_str(&line);
    }

    lines
}

fn append_to_workspace_deps(
    path: &Path,
    content: &str,
    new_lines: &str,
) -> Result<(), String> {
    // Find [workspace.dependencies] section
    let section_header = "[workspace.dependencies]";

    let new_content = if let Some(idx) = content.find(section_header) {
        // Find end of this section (next section or end of file)
        let section_start = idx + section_header.len();
        let rest = &content[section_start..];

        // Find next section header or end
        let section_end = rest
            .find("\n[")
            .map(|i| section_start + i)
            .unwrap_or(content.len());

        // Insert new lines before the next section
        let mut result = String::with_capacity(content.len() + new_lines.len());
        result.push_str(&content[..section_end]);
        if !result.ends_with('\n') {
            result.push('\n');
        }
        result.push_str(new_lines);
        result.push_str(&content[section_end..]);
        result
    } else {
        // No [workspace.dependencies] section, create it
        let mut result = content.to_string();
        if !result.ends_with('\n') {
            result.push('\n');
        }
        result.push_str("\n[workspace.dependencies]\n");
        result.push_str(new_lines);
        result
    };

    std::fs::write(path, new_content)
        .map_err(|e| format!("failed to write workspace Cargo.toml: {e}"))?;

    Ok(())
}
