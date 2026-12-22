//! Packages: a directory with a file `package.rhom` that names the package
//! and says which other packages it needs.
//!
//! ```text
//! package(
//!     name: "orbit",
//!     version: "0.1.0",
//!     main: "src/orbit.rhom",
//!     needs: ["sdl", "wgpu", "../shapes"])
//! ```
//!
//! A need without a `/` is a package that comes with Rhom (`lib/` here); any
//! other is the directory of a package, from the directory of this file.

use crate::ast::{Expr, ExprKind};
use crate::diag::{nearest, Diagnostic, Pos};
use crate::parser::parse;
use std::path::{Path, PathBuf};

pub const FILE: &str = "package.rhom";

const PARTS: [&str; 4] = ["name", "version", "main", "needs"];

const EXAMPLE: &str = "a package file looks like this: `package(name: \"orbit\", version: \"0.1.0\", main: \"orbit.rhom\", needs: [\"sdl\"])`";

/// What a package file says.
pub struct Manifest {
    pub name: String,
    pub version: String,
    /// The file that `import name` loads, and that `rhom run` starts with.
    pub main: Option<(String, Pos)>,
    pub needs: Vec<(String, Pos)>,
}

/// A package that the image knows.
#[derive(Clone)]
pub struct Package {
    pub name: String,
    pub dir: PathBuf,
    pub main: PathBuf,
    /// The names of the packages it needs.
    pub needs: Vec<String>,
}

impl Package {
    /// Where the package's modules are: beside its main file.
    pub fn src(&self) -> &Path {
        self.main.parent().unwrap_or(&self.dir)
    }
}

fn text(part: &str, value: &Expr) -> Result<String, Diagnostic> {
    match &value.kind {
        ExprKind::Str(s) => Ok(s.clone()),
        _ => Err(Diagnostic::new(format!("`{part}` of a package must be text in double quotes"), value.pos).hint(format!("as in `{part}: \"...\"`"))),
    }
}

pub fn read(source: &str) -> Result<Manifest, Diagnostic> {
    let forms = parse(source)?;
    let (args, pos) = match &forms[..] {
        [Expr { kind: ExprKind::Call { callee, args }, pos }] if matches!(&callee.kind, ExprKind::Name(name) if name == "package") => (args, *pos),
        [] => return Err(Diagnostic::new("this package file is empty", Pos { line: 1, col: 1 }).hint(EXAMPLE)),
        [first, ..] => return Err(Diagnostic::new("a package file holds one `package(...)` and nothing else", forms.get(1).unwrap_or(first).pos).hint(EXAMPLE)),
    };
    let mut manifest = Manifest { name: String::new(), version: String::new(), main: None, needs: Vec::new() };
    let mut seen: Vec<&str> = Vec::new();
    for arg in args {
        let ExprKind::Named { name, value } = &arg.kind else {
            return Err(Diagnostic::new("each part of a package has a name before it", arg.pos).hint(EXAMPLE));
        };
        if seen.contains(&name.as_str()) {
            return Err(Diagnostic::new(format!("`{name}` is given twice"), arg.pos));
        }
        seen.push(name);
        match name.as_str() {
            "name" => {
                manifest.name = text(name, value)?;
                let plain = !manifest.name.is_empty() && manifest.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !manifest.name.starts_with(|c: char| c.is_ascii_digit());
                if !plain {
                    return Err(Diagnostic::new(format!("\"{}\" cannot be the name of a package", manifest.name), value.pos).hint("a package is imported by its name, so the name is letters, digits and `_`, and does not start with a digit"));
                }
            }
            "version" => manifest.version = text(name, value)?,
            "main" => manifest.main = Some((text(name, value)?, value.pos)),
            "needs" => {
                let ExprKind::Array(items) = &value.kind else {
                    return Err(Diagnostic::new("`needs` of a package must be a list in square brackets", value.pos).hint("as in `needs: [\"sdl\", \"../shapes\"]`"));
                };
                for item in items {
                    manifest.needs.push((text("needs", item)?, item.pos));
                }
            }
            _ => {
                let hint = match nearest(name, PARTS.iter().copied()) {
                    Some(near) => format!("did you mean `{near}`?"),
                    None => format!("the parts of a package are: {}", PARTS.join(", ")),
                };
                return Err(Diagnostic::new(format!("a package has no part called `{name}`"), arg.pos).hint(hint));
            }
        }
    }
    if manifest.name.is_empty() {
        return Err(Diagnostic::new("the package has no name", pos).hint("add `name: \"...\"`; other packages import it by that name"));
    }
    Ok(manifest)
}

/// A need that is a directory, not the name of a package that comes with Rhom.
pub fn is_path(need: &str) -> bool {
    need.contains('/') || need.starts_with('.')
}

/// The directories where the packages that come with Rhom are looked for:
/// `RHOM_HOME/lib`, beside the program that is running, and where Rhom was built.
fn homes() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("RHOM_HOME") {
        dirs.push(PathBuf::from(home).join("lib"));
    }
    if let Some(bin) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)) {
        dirs.push(bin.join("../lib/rhom"));
        dirs.push(bin.join("../share/rhom/lib"));
    }
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("lib"));
    dirs
}

/// The directory of a package that comes with Rhom.
pub fn bundled(name: &str) -> Option<PathBuf> {
    homes().into_iter().map(|dir| dir.join(name)).find(|dir| dir.join(FILE).is_file())
}

/// The names of the packages that come with Rhom, sorted.
pub fn bundled_names() -> Vec<String> {
    let mut names: Vec<String> = homes()
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join(FILE).is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.dedup();
    names
}
