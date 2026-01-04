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

    // Find workspace root
    let workspace_root = find_workspace_root()?;
    let workspace_toml_path = workspace_root.join("Cargo.toml");
    let workspace_content = std::fs::read_to_string(&workspace_toml_path)
        .map_err(|e| format!("failed to read workspace Cargo.toml: {e}"))?;

    // Parse workspace to find first member
    let workspace_doc: Table = toml::from_str(&workspace_content)
        .map_err(|e| format!("failed to parse workspace Cargo.toml: {e}"))?;

    let member_path = find_first_member(&workspace_root, &workspace_doc)?;
    let member_toml_path = member_path.join("Cargo.toml");

    // Save original member Cargo.toml
    let original_content = std::fs::read_to_string(&member_toml_path)
        .map_err(|e| format!("failed to read member Cargo.toml: {e}"))?;

    // Build cargo add command
    let mut cmd = Command::new("cargo");
    cmd.arg("add");
    cmd.arg("--manifest-path");
    cmd.arg(&member_toml_path);

    for crate_name in &args.crates {
        cmd.arg(crate_name);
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

fn find_first_member(workspace_root: &Path, doc: &Table) -> Result<PathBuf, String> {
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
        if pattern_str.contains('*') {
            for entry in glob::glob(&pattern_str)
                .map_err(|e| format!("invalid glob pattern: {e}"))?
            {
                if let Ok(path) = entry {
                    if path.join("Cargo.toml").exists() {
                        return Ok(path);
                    }
                }
            }
        } else if full_pattern.join("Cargo.toml").exists() {
            return Ok(full_pattern);
        }
    }

    Err("no member packages found".to_string())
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
