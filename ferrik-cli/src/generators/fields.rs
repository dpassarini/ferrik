//! Field type parsing and naming helpers for Ferrik code generators.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

/// Supported CLI field types from SPEC.md Section 3.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldType {
    String,
    Text,
    Int,
    BigInt,
    Decimal,
    Bool,
    DateTime,
    References,
}

/// Parsed field specification (e.g. `title:string`, `user:references`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSpec {
    /// Original field name provided on the CLI (in snake_case).
    pub raw_name: String,
    /// Database column and Rust struct field name (`user_id` for `user:references`).
    pub column_name: String,
    /// Parsed field type.
    pub field_type: FieldType,
    /// Referenced table name when `field_type == FieldType::References`.
    pub references_table: Option<String>,
}

impl FieldSpec {
    /// Parses a `name:type` argument.
    pub fn parse(input: &str) -> Result<Self> {
        let Some((name_part, type_part)) = input.split_once(':') else {
            bail!(
                "Invalid field specification '{}': expected `<name>:<type>` (e.g. `title:string`)",
                input
            );
        };

        let raw_name = to_snake_case(name_part.trim());
        if raw_name.is_empty() || !is_valid_ident(&raw_name) {
            bail!("Invalid field name '{}' in '{}'", name_part, input);
        }

        let field_type = match type_part.trim().to_ascii_lowercase().as_str() {
            "string" => FieldType::String,
            "text" => FieldType::Text,
            "int" | "integer" => FieldType::Int,
            "bigint" => FieldType::BigInt,
            "float" | "decimal" => FieldType::Decimal,
            "bool" | "boolean" => FieldType::Bool,
            "datetime" => FieldType::DateTime,
            "references" => FieldType::References,
            other => bail!(
                "Unsupported field type '{}' in '{}'. Supported: string, text, int, integer, bigint, float, decimal, bool, datetime, references",
                other,
                input
            ),
        };

        let (column_name, references_table) = if field_type == FieldType::References {
            let base = raw_name.strip_suffix("_id").unwrap_or(&raw_name).to_string();
            (format!("{}_id", base), Some(pluralize(&base)))
        } else {
            (raw_name.clone(), None)
        };

        Ok(Self {
            raw_name,
            column_name,
            field_type,
            references_table,
        })
    }

    /// Rust type used in the SeaORM `Model` and `InputDTO`.
    pub fn rust_type(&self) -> &'static str {
        match self.field_type {
            FieldType::String | FieldType::Text => "String",
            FieldType::Int | FieldType::References => "i32",
            FieldType::BigInt => "i64",
            FieldType::Decimal => "rust_decimal::Decimal",
            FieldType::Bool => "bool",
            FieldType::DateTime => "sea_orm::prelude::DateTimeWithTimeZone",
        }
    }

    /// SeaORM `ColumnDef` builder expression for migrations.
    pub fn sea_orm_column_expr(&self) -> &'static str {
        match self.field_type {
            FieldType::String => "string(col).not_null()",
            FieldType::Text => "text(col).not_null()",
            FieldType::Int | FieldType::References => "integer(col).not_null()",
            FieldType::BigInt => "big_integer(col).not_null()",
            FieldType::Decimal => "decimal(col).not_null()",
            FieldType::Bool => "boolean(col).not_null().default(false)",
            FieldType::DateTime => "timestamp_with_time_zone(col).not_null()",
        }
    }

    /// Schema metadata type string stored in `.ferrik/schema.json`.
    pub fn schema_type(&self) -> &'static str {
        match self.field_type {
            FieldType::String => "string",
            FieldType::Text => "text",
            FieldType::Int | FieldType::References => "integer",
            FieldType::BigInt => "bigint",
            FieldType::Decimal => "decimal",
            FieldType::Bool => "boolean",
            FieldType::DateTime => "datetime",
        }
    }

    /// PascalCase SeaORM migration `Iden` variant name.
    pub fn iden_variant(&self) -> String {
        to_pascal_case(&self.column_name)
    }

    /// Human-readable label for HTML forms and tables.
    pub fn label(&self) -> String {
        self.column_name
            .split('_')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let mut c = p.chars();
                match c.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Default empty/sample literal for `new` form view structs.
    pub fn default_rust_value(&self) -> &'static str {
        match self.field_type {
            FieldType::String | FieldType::Text => "String::new()",
            FieldType::Int | FieldType::References => "0",
            FieldType::BigInt => "0",
            FieldType::Decimal => "rust_decimal::Decimal::ZERO",
            FieldType::Bool => "false",
            FieldType::DateTime => "chrono::Utc::now().fixed_offset()",
        }
    }

    /// Valid sample JSON value used in auto-generated tests.
    pub fn sample_json_value(&self, updated: bool) -> String {
        match self.field_type {
            FieldType::String => {
                if updated {
                    format!("\"Updated {}\"", self.column_name)
                } else {
                    format!("\"Sample {}\"", self.column_name)
                }
            }
            FieldType::Text => {
                if updated {
                    "\"Updated detailed body content\"".to_string()
                } else {
                    "\"Sample detailed body content\"".to_string()
                }
            }
            FieldType::Int | FieldType::References => {
                if updated { "2".to_string() } else { "1".to_string() }
            }
            FieldType::BigInt => {
                if updated { "200".to_string() } else { "100".to_string() }
            }
            FieldType::Decimal => {
                if updated { "\"19.99\"".to_string() } else { "\"9.99\"".to_string() }
            }
            FieldType::Bool => {
                if updated { "false".to_string() } else { "true".to_string() }
            }
            FieldType::DateTime => "\"2026-01-01T12:00:00Z\"".to_string(),
        }
    }

    /// Valid sample HTML form string value used in auto-generated tests.
    pub fn sample_form_value(&self, updated: bool) -> String {
        match self.field_type {
            FieldType::String => {
                if updated {
                    format!("Updated {}", self.column_name)
                } else {
                    format!("Sample {}", self.column_name)
                }
            }
            FieldType::Text => {
                if updated {
                    "Updated detailed body content".to_string()
                } else {
                    "Sample detailed body content".to_string()
                }
            }
            FieldType::Int | FieldType::References => {
                if updated { "2".to_string() } else { "1".to_string() }
            }
            FieldType::BigInt => {
                if updated { "200".to_string() } else { "100".to_string() }
            }
            FieldType::Decimal => {
                if updated { "19.99".to_string() } else { "9.99".to_string() }
            }
            FieldType::Bool => {
                if updated { "false".to_string() } else { "true".to_string() }
            }
            FieldType::DateTime => "2026-01-01T12:00:00Z".to_string(),
        }
    }
}

/// Parses a slice of `name:type` strings into [`FieldSpec`]s and rejects duplicate columns.
pub fn parse_fields(raw_fields: &[String]) -> Result<Vec<FieldSpec>> {
    let mut parsed = Vec::with_capacity(raw_fields.len());
    let mut seen = std::collections::HashSet::new();
    for raw in raw_fields {
        let spec = FieldSpec::parse(raw)?;
        if !seen.insert(spec.column_name.clone()) {
            bail!(
                "Duplicate field column '{}' in field list",
                spec.column_name
            );
        }
        parsed.push(spec);
    }
    Ok(parsed)
}

const RESERVED_IDENTS: &[&str] = &[
    // Rust strict & reserved keywords
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
    "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
    "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true",
    "type", "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "gen",
    "macro", "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
    // SeaORM / Ferrik reserved names
    "id", "table", "migration",
];

/// Checks if a string is a valid non-reserved ASCII Rust identifier.
pub fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let syntax_ok = (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    syntax_ok && !RESERVED_IDENTS.contains(&s)
}

/// Converts `PascalCase`, `camelCase`, or `kebab-case` into `snake_case`.
pub fn to_snake_case(input: &str) -> String {
    let mut out = String::new();
    let mut prev_lower_or_digit = false;
    for ch in input.chars() {
        if ch == '-' || ch == ' ' || ch == '_' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_lower_or_digit = false;
        } else if ch.is_ascii_uppercase() {
            if prev_lower_or_digit && !out.ends_with('_') {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
            prev_lower_or_digit = false;
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_lower_or_digit = ch.is_ascii_alphanumeric();
        }
    }
    out.trim_matches('_').to_string()
}

/// Converts `snake_case` or `kebab-case` into `PascalCase`.
pub fn to_pascal_case(input: &str) -> String {
    input
        .split(['_', '-', ' '])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// Simple deterministic English pluralizer for resource/table names.
pub fn pluralize(word: &str) -> String {
    let lower = to_snake_case(word);
    if lower.is_empty() {
        return lower;
    }
    if lower.ends_with('s')
        || lower.ends_with('x')
        || lower.ends_with('z')
        || lower.ends_with("ch")
        || lower.ends_with("sh")
    {
        if lower.ends_with("ss")
            || lower.ends_with('x')
            || lower.ends_with('z')
            || lower.ends_with("ch")
            || lower.ends_with("sh")
        {
            format!("{}es", lower)
        } else {
            lower
        }
    } else if lower.ends_with('y')
        && !matches!(
            lower.chars().rev().nth(1),
            Some('a' | 'e' | 'i' | 'o' | 'u')
        )
    {
        format!("{}ies", &lower[..lower.len() - 1])
    } else {
        format!("{}s", lower)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_supported_field_types() {
        let specs = parse_fields(&[
            "title:string".into(),
            "body:text".into(),
            "views:int".into(),
            "count:integer".into(),
            "total:bigint".into(),
            "price:decimal".into(),
            "rating:float".into(),
            "published:bool".into(),
            "published_at:datetime".into(),
            "user:references".into(),
        ])
        .unwrap();

        assert_eq!(specs.len(), 10);
        assert_eq!(specs[0].rust_type(), "String");
        assert_eq!(specs[2].rust_type(), "i32");
        assert_eq!(specs[4].rust_type(), "i64");
        assert_eq!(specs[5].rust_type(), "rust_decimal::Decimal");
        assert_eq!(specs[7].rust_type(), "bool");
        assert_eq!(specs[9].column_name, "user_id");
        assert_eq!(specs[9].references_table.as_deref(), Some("users"));
    }

    #[test]
    fn rejects_invalid_field_specs() {
        assert!(FieldSpec::parse("no_colon").is_err());
        assert!(FieldSpec::parse("123:string").is_err());
        assert!(FieldSpec::parse("title:unknown").is_err());
    }

    #[test]
    fn converts_casing_and_plurals() {
        assert_eq!(to_snake_case("BlogPost"), "blog_post");
        assert_eq!(to_pascal_case("blog_post"), "BlogPost");
        assert_eq!(pluralize("post"), "posts");
        assert_eq!(pluralize("category"), "categories");
        assert_eq!(pluralize("box"), "boxes");
        assert_eq!(pluralize("address"), "addresses");
        assert_eq!(pluralize("day"), "days");
    }
}
