// SPDX-License-Identifier: GPL-3.0-or-later
//! What is made from the registry for other languages: the interface's TypeScript in
//! `apps/ui/src/gen`, and `schema.json`, for an engine in C#. The test fails when a file isn't
//! what the registry gives now, and writes the files instead when [`UPDATE`] is set.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use schemars::generate::{SchemaGenerator, SchemaSettings};
use serde_json::{Map, Value, json};
use ts_rs::{TS, TypeVisitor};

use crate::error::{ERRORS, ErrorData};
use crate::registry::{Method, Notification, Shape, Visitor, each_method, each_notification};
use crate::types::PROTOCOL;

/// Set this variable to write the files.
const UPDATE: &str = "KAIRO_RPC_UPDATE";
/// Where the files are, from this crate's folder.
const TYPESCRIPT: &str = "../../apps/ui/src/gen";
const SCHEMA: &str = "schema.json";

const HEADER: &str = "\
// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.
";

/// `schema.json`, as far as `$defs`.
pub(crate) fn schema() -> Value {
    Generator::run().schema()
}

struct Generator {
    config: ts_rs::Config,
    /// The TypeScript files by name.
    typescript: BTreeMap<String, String>,
    /// `RpcMethods`: its imports and its lines.
    imports: BTreeSet<String>,
    lines: String,
    schemas: SchemaGenerator,
    methods: Map<String, Value>,
    notifications: Map<String, Value>,
}

impl Generator {
    fn run() -> Self {
        let mut generator = Self {
            // JSON.parse gives numbers, never a bigint.
            config: ts_rs::Config::new().with_large_int("number"),
            typescript: BTreeMap::new(),
            imports: BTreeSet::new(),
            lines: String::new(),
            schemas: SchemaSettings::draft2020_12().into_generator(),
            methods: Map::new(),
            notifications: Map::new(),
        };
        each_method(&mut generator);
        each_notification(&mut generator);
        generator.visit::<Notification>();
        generator.visit::<ErrorData>();
        generator.schemas.subschema_for::<ErrorData>();
        generator
    }

    /// The TypeScript files by name.
    fn typescript(mut self) -> BTreeMap<String, String> {
        let mut map = HEADER.to_owned();
        for name in &self.imports {
            map += &format!("import type {{ {name} }} from \"./{name}\";\n");
        }
        map += "\n/** What each method takes and answers. */\nexport interface RpcMethods {\n";
        map += &self.lines;
        map += "}\n";
        self.typescript.insert("RpcMethods.ts".to_owned(), map);
        self.typescript
    }

    fn schema(mut self) -> Value {
        let errors: Map<String, Value> = ERRORS
            .iter()
            .map(|(code, variant)| (kind(variant), json!(code)))
            .collect();
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "Kairo's engine contract",
            "description": "Made from crates/kairo-rpc; don't edit. Its README says how to change \
                the contract. The types are in $defs. A reader passes over fields, enum values \
                and notifications that aren't here: a newer minor version may have added them.",
            "protocol": PROTOCOL,
            "methods": self.methods,
            "notifications": self.notifications,
            "errors": errors,
            "$defs": self.schemas.take_definitions(true),
        })
    }
}

impl Visitor for Generator {
    fn method<M: Method<Result: Shape> + Shape>(&mut self, doc: &str) {
        self.visit::<M>();
        self.visit::<M::Result>();
        let (params, result) = (M::name(&self.config), M::Result::name(&self.config));
        let doc_lines: String = doc.lines().map(|line| format!("   *{line}\n")).collect();
        self.lines += &format!(
            "  /**\n{doc_lines}   */\n  \"{}\": {{ params: {params}; result: {result} }};\n",
            M::NAME
        );
        self.imports.extend([params, result]);
        let entry = json!({
            "description": one_line(doc),
            "params": self.schemas.subschema_for::<M>(),
            "result": self.schemas.subschema_for::<M::Result>(),
        });
        self.methods.insert(M::NAME.to_owned(), entry);
    }

    fn notification<P: Shape>(&mut self, name: &'static str, doc: &str) {
        let entry = json!({
            "description": one_line(doc),
            "params": self.schemas.subschema_for::<P>(),
        });
        self.notifications.insert(name.to_owned(), entry);
    }
}

/// Adds a type's TypeScript file, and those of the types in it.
impl TypeVisitor for Generator {
    fn visit<T: TS + 'static + ?Sized>(&mut self) {
        // A type without a path, such as `number`, needs no file.
        let Some(path) = T::output_path() else { return };
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if self.typescript.contains_key(&name) {
            return;
        }
        let text = T::export_to_string(&self.config).unwrap();
        // ts-rs's own header is one line, and it leaves spaces at the ends of lines.
        let (_, text) = text.split_once('\n').unwrap();
        let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
        let text = format!("{HEADER}{}\n", lines.join("\n").trim_end());
        self.typescript.insert(name, text);
        T::visit_dependencies(self);
    }
}

/// An error's kind as JSON spells it.
pub(crate) fn kind(variant: &str) -> String {
    let (first, rest) = variant.split_at(1);
    first.to_lowercase() + rest
}

fn one_line(doc: &str) -> String {
    doc.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Every file as it should be, by its path from this crate's folder.
fn files() -> BTreeMap<String, String> {
    let schema = serde_json::to_string_pretty(&schema()).unwrap() + "\n";
    let typescript = Generator::run().typescript();
    let typescript = typescript.into_iter();
    typescript
        .map(|(name, text)| (format!("{TYPESCRIPT}/{name}"), text))
        .chain([(SCHEMA.to_owned(), schema)])
        .collect()
}

#[test]
fn the_generated_files_are_up_to_date() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let update = std::env::var_os(UPDATE).is_some();
    let files = files();
    let mut stale = Vec::new();
    if update {
        fs::create_dir_all(here.join(TYPESCRIPT)).unwrap();
    }
    for (path, text) in &files {
        // Windows' git may have checked the file out with CRLF.
        let found = fs::read_to_string(here.join(path)).unwrap_or_default();
        if found.replace("\r\n", "\n") == *text {
            continue;
        }
        if update {
            fs::write(here.join(path), text).unwrap();
        } else {
            stale.push(path.clone());
        }
    }
    // The folder is only for generated files: one that is left over goes.
    for entry in fs::read_dir(here.join(TYPESCRIPT)).into_iter().flatten() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let path = format!("{TYPESCRIPT}/{name}");
        if files.contains_key(&path) {
            continue;
        }
        if update {
            fs::remove_file(here.join(path)).unwrap();
        } else {
            stale.push(path);
        }
    }
    assert!(
        stale.is_empty(),
        "not what the registry gives: {stale:#?}\nrun {UPDATE}=1 cargo test -p kairo-rpc"
    );
}
