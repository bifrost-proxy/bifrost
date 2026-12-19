use crate::error::{BifrostError, Result};
use crate::matcher::factory::parse_pattern;
use crate::protocol::Protocol;
use crate::rule::filter::{parse_filter, parse_line_props, Filter, LineProps};
use regex::Regex;
use std::collections::HashMap;
use std::sync::Arc;

use super::types::Rule;
use super::ValueStore;

mod types;

pub use types::{
    CodeFix, ParseError, ParseErrorSeverity, ParseResult, ScriptReference, ValidationResult,
    VariableInfo,
};

pub fn extract_inline_variables(text: &str) -> HashMap<String, String> {
    let mut values = HashMap::new();
    extract_markdown_value_blocks(text, &mut values);
    values
}

const INCLUDE_FILTER_PREFIX: &str = "includeFilter://";
const EXCLUDE_FILTER_PREFIX: &str = "excludeFilter://";
const LINE_PROPS_PREFIX: &str = "lineProps://";

type ParsedPatternResult = (
    Vec<String>,
    Vec<(Protocol, String)>,
    Vec<Filter>,
    Vec<Filter>,
    LineProps,
);

fn normalize_line_block_tokens(content: &str) -> String {
    let tokens: Vec<&str> = content.split_whitespace().collect();
    if tokens.len() < 2 {
        return content.to_string();
    }

    let mut patterns = Vec::new();
    let mut operations = Vec::new();

    for token in tokens {
        if token.starts_with(INCLUDE_FILTER_PREFIX)
            || token.starts_with(EXCLUDE_FILTER_PREFIX)
            || token.starts_with(LINE_PROPS_PREFIX)
        {
            operations.push(token);
            continue;
        }

        if let Some(caps) = PROTOCOL_REGEX.captures(token) {
            let proto_name = caps.get(1).unwrap().as_str();
            if Protocol::parse(proto_name).is_some()
                || Protocol::parse(Protocol::resolve_alias(proto_name)).is_some()
            {
                operations.push(token);
                continue;
            }
        }

        patterns.push(token);
    }

    if patterns.is_empty() || operations.is_empty() {
        return content.to_string();
    }

    let normalized = patterns.into_iter().chain(operations).collect::<Vec<_>>();

    normalized.join(" ")
}

lazy_static::lazy_static! {
    static ref PROTOCOL_REGEX: Regex = Regex::new(r"^([a-zA-Z][a-zA-Z0-9\-]*)://(.*)$").unwrap();
    static ref INLINE_VALUES_REGEX: Regex = Regex::new(r"\{([a-zA-Z_][a-zA-Z0-9_.\-]*)\}").unwrap();
    static ref HOST_PORT_REGEX: Regex = Regex::new(r"^(localhost|\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}|\[[:0-9a-fA-F]+\]):(\d+)(/.*)?$").unwrap();
    static ref DOMAIN_LIKE_PATTERN_REGEX: Regex =
        Regex::new(r"^(?:\*\.)?(?:[A-Za-z0-9-]+\.)+[A-Za-z0-9-]+(?::\d+)?(?:/.*)?$").unwrap();
    static ref BARE_HOST_PATH_TARGET_REGEX: Regex = Regex::new(
        r"^((localhost)|(\d{1,3}(?:\.\d{1,3}){3})|(\[[0-9A-Fa-f:]+\])|(([A-Za-z0-9-]+\.)+[A-Za-z0-9-]+))(?::\d+)?([/?#].*)$"
    ).unwrap();
}

pub struct RuleParser {
    values: HashMap<String, String>,
}

impl RuleParser {
    pub fn new() -> Self {
        Self {
            values: HashMap::new(),
        }
    }

    pub fn with_values(values: HashMap<String, String>) -> Self {
        Self { values }
    }

    pub fn from_store(store: &dyn ValueStore) -> Self {
        Self {
            values: store.as_hashmap(),
        }
    }

    pub fn set_value(&mut self, key: String, value: String) {
        self.values.insert(key, value);
    }

    pub fn merge_from_store(&mut self, store: &dyn ValueStore) {
        for (k, v) in store.list() {
            self.values.entry(k).or_insert(v);
        }
    }

    pub fn values(&self) -> &HashMap<String, String> {
        &self.values
    }

    pub fn parse_line(&self, line: &str) -> Result<Vec<Rule>> {
        parse_line_with_values(line, &self.values)
    }

    pub fn parse_rules(&self, text: &str) -> Result<Vec<Rule>> {
        parse_rules_with_values(text, &self.values)
    }

    pub fn parse_rules_with_inline_values(
        &self,
        text: &str,
    ) -> Result<(Vec<Rule>, HashMap<String, String>)> {
        let mut merged_values = self.values.clone();
        let text = extract_markdown_value_blocks(text, &mut merged_values);

        let rules = parse_rules_with_values(&text, &merged_values)?;
        let inline_values: HashMap<String, String> = merged_values
            .into_iter()
            .filter(|(k, _)| !self.values.contains_key(k))
            .collect();

        Ok((rules, inline_values))
    }

    pub fn parse_rules_tolerant(&self, text: &str) -> ParseResult {
        let mut merged_values = self.values.clone();
        let text = extract_markdown_value_blocks(text, &mut merged_values);
        parse_rules_tolerant_with_values(&text, &merged_values)
    }

    pub fn parse_rules_tolerant_with_inline_values(
        &self,
        text: &str,
    ) -> (ParseResult, HashMap<String, String>) {
        let mut merged_values = self.values.clone();
        let text = extract_markdown_value_blocks(text, &mut merged_values);

        let result = parse_rules_tolerant_with_values(&text, &merged_values);
        let inline_values: HashMap<String, String> = merged_values
            .into_iter()
            .filter(|(k, _)| !self.values.contains_key(k))
            .collect();

        (result, inline_values)
    }

    pub fn validate_rules(&self, text: &str) -> Vec<ParseError> {
        self.parse_rules_tolerant(text).errors
    }
}

impl Default for RuleParser {
    fn default() -> Self {
        Self::new()
    }
}

pub fn parse_line(line: &str) -> Result<Vec<Rule>> {
    parse_line_with_values(line, &HashMap::new())
}

pub fn parse_rules(text: &str) -> Result<Vec<Rule>> {
    parse_rules_with_values(text, &HashMap::new())
}

pub fn parse_rules_tolerant(text: &str) -> ParseResult {
    parse_rules_tolerant_with_values(text, &HashMap::new())
}

pub fn validate_rules(text: &str) -> Vec<ParseError> {
    validate_rules_with_context(text, &HashMap::new()).errors
}

pub fn validate_rules_with_context(
    text: &str,
    global_values: &HashMap<String, String>,
) -> ValidationResult {
    let mut result = ValidationResult::default();

    let mut local_values: HashMap<String, String> = HashMap::new();
    let mut value_definitions: HashMap<String, (usize, usize)> = HashMap::new();

    validate_code_blocks(text, &mut result, &mut local_values, &mut value_definitions);

    let mut merged_values = global_values.clone();
    merged_values.extend(local_values.clone());

    for name in merged_values.keys() {
        let (line, source) = if let Some((start_line, _)) = value_definitions.get(name) {
            (*start_line, "local".to_string())
        } else {
            (0, "global".to_string())
        };
        result.defined_variables.push(VariableInfo {
            name: name.clone(),
            source,
            defined_at: if line > 0 { Some(line) } else { None },
        });
    }

    let clean_text = extract_markdown_value_blocks(text, &mut HashMap::new());

    let mut in_line_block = false;
    let mut line_block_content = String::new();
    let mut line_block_start: usize = 1;
    let mut current_line = String::new();
    let mut start_line_num: usize = 1;

    for (line_num, line) in clean_text.lines().enumerate() {
        let line_num = line_num + 1;
        let trimmed = line.trim();

        if in_line_block {
            if trimmed == "`" {
                in_line_block = false;
                let block_line =
                    normalize_line_block_tokens(&line_block_content.trim().replace('\n', " "));
                if !block_line.is_empty() {
                    validate_rule_line(&block_line, line_block_start, &merged_values, &mut result);
                }
                line_block_content.clear();
            } else {
                line_block_content.push_str(trimmed);
                line_block_content.push('\n');
            }
            continue;
        }

        if trimmed.starts_with("line`") {
            in_line_block = true;
            line_block_start = line_num;
            let after_marker = trimmed.strip_prefix("line`").unwrap_or("");
            if !after_marker.is_empty() {
                line_block_content.push_str(after_marker);
                line_block_content.push('\n');
            }
            continue;
        }

        if let Some(stripped) = trimmed.strip_suffix('\\') {
            if current_line.is_empty() {
                start_line_num = line_num;
            }
            current_line.push_str(stripped);
            current_line.push(' ');
            continue;
        }

        let (effective_line, effective_line_num) = if !current_line.is_empty() {
            current_line.push_str(trimmed);
            let line_ref = current_line.clone();
            current_line.clear();
            (line_ref, start_line_num)
        } else {
            (trimmed.to_string(), line_num)
        };

        let effective_trimmed = effective_line.trim();

        if effective_trimmed.is_empty() || effective_trimmed.starts_with('#') {
            continue;
        }

        validate_rule_line(
            effective_trimmed,
            effective_line_num,
            &merged_values,
            &mut result,
        );
    }

    if !current_line.is_empty() {
        let effective_trimmed = current_line.trim();
        if !effective_trimmed.is_empty() && !effective_trimmed.starts_with('#') {
            validate_rule_line(
                effective_trimmed,
                start_line_num,
                &merged_values,
                &mut result,
            );
        }
    }

    if in_line_block {
        let error = ParseError::with_range(
            line_block_start,
            1,
            5,
            format!(
                "Unclosed line block starting at line {}. Missing closing '`' delimiter.",
                line_block_start
            ),
        )
        .with_code("E006")
        .with_suggestion("Add '`' on a new line to close the line block.".to_string());
        result.errors.push(error);

        if !line_block_content.is_empty() {
            let block_line =
                normalize_line_block_tokens(&line_block_content.trim().replace('\n', " "));
            if !block_line.is_empty() {
                if let Ok(rules) = parse_line_with_values(&block_line, &merged_values) {
                    result.rule_count += rules.len();
                }
            }
        }
    }

    result.valid = result.errors.is_empty();
    result
}

fn validate_rule_line(
    line: &str,
    line_num: usize,
    values: &HashMap<String, String>,
    result: &mut ValidationResult,
) {
    let parsed = parse_line_with_values(line, values);
    // Generic diagnostics can quote malformed ports, variables or parenthesized
    // values. Do not include them when the rejected target may contain secrets.
    if !matches!(&parsed, Err(BifrostError::Parse(msg)) if msg == INVALID_TUNNEL_TARGET) {
        validate_variable_references(line, line_num, values, result);
        extract_script_references(line, line_num, result);
        validate_filter_values(line, line_num, result);
        validate_protocol_values(line, line_num, result);
    }
    match parsed {
        Ok(rules) => result.rule_count += rules.len(),
        Err(e) => result
            .errors
            .push(create_detailed_parse_error(line_num, line, &e)),
    }
}

fn validate_filter_values(line: &str, line_num: usize, result: &mut ValidationResult) {
    let include_filter_re = regex::Regex::new(r"includeFilter://`?\(?([^)`\s]+)\)?`?").unwrap();
    let exclude_filter_re = regex::Regex::new(r"excludeFilter://`?\(?([^)`\s]+)\)?`?").unwrap();

    for cap in include_filter_re.captures_iter(line) {
        let filter_value = &cap[1];
        if let Err(e) = crate::syntax::validate_filter_value(filter_value) {
            let warning = ParseError::with_range(line_num, 1, line.len(), e.message.clone())
                .with_severity(ParseErrorSeverity::Warning)
                .with_code("W004")
                .with_suggestion(e.suggestion.unwrap_or_default());
            result.warnings.push(warning);
        }
    }

    for cap in exclude_filter_re.captures_iter(line) {
        let filter_value = &cap[1];
        if let Err(e) = crate::syntax::validate_filter_value(filter_value) {
            let warning = ParseError::with_range(line_num, 1, line.len(), e.message.clone())
                .with_severity(ParseErrorSeverity::Warning)
                .with_code("W004")
                .with_suggestion(e.suggestion.unwrap_or_default());
            result.warnings.push(warning);
        }
    }
}

fn extract_script_references(line: &str, line_num: usize, result: &mut ValidationResult) {
    let req_script_pattern = regex::Regex::new(r"reqScript://([^\s]+)").unwrap();
    let res_script_pattern = regex::Regex::new(r"resScript://([^\s]+)").unwrap();
    let res_stream_script_pattern = regex::Regex::new(r"resStreamScript://([^\s]+)").unwrap();
    let decode_script_pattern = regex::Regex::new(r"decode://([^\s]+)").unwrap();

    for cap in req_script_pattern.captures_iter(line) {
        let script_name = cap[1].to_string();
        if script_name.starts_with('{') && script_name.ends_with('}') {
            continue;
        }
        result.script_references.push(ScriptReference {
            name: script_name,
            script_type: "request".to_string(),
            line: line_num,
        });
    }

    for cap in res_script_pattern.captures_iter(line) {
        let script_name = cap[1].to_string();
        if script_name.starts_with('{') && script_name.ends_with('}') {
            continue;
        }
        result.script_references.push(ScriptReference {
            name: script_name,
            script_type: "response".to_string(),
            line: line_num,
        });
    }

    for cap in res_stream_script_pattern.captures_iter(line) {
        let script_name = cap[1].to_string();
        if script_name.starts_with('{') && script_name.ends_with('}') {
            continue;
        }
        result.script_references.push(ScriptReference {
            name: script_name,
            script_type: "response".to_string(),
            line: line_num,
        });
    }

    for cap in decode_script_pattern.captures_iter(line) {
        let script_name = cap[1].to_string();
        result.script_references.push(ScriptReference {
            name: script_name,
            script_type: "decode".to_string(),
            line: line_num,
        });
    }
}

fn validate_code_blocks(
    text: &str,
    result: &mut ValidationResult,
    local_values: &mut HashMap<String, String>,
    value_definitions: &mut HashMap<String, (usize, usize)>,
) {
    let mut in_code_block = false;
    let mut code_block_start: usize = 0;
    let mut code_block_backticks: usize = 0;
    let mut code_block_name = String::new();
    let mut code_block_content = String::new();

    for (line_num, line) in text.lines().enumerate() {
        let line_num = line_num + 1;
        let trimmed = line.trim();

        if !in_code_block {
            if trimmed.starts_with("```") {
                let backtick_count = trimmed.chars().take_while(|c| *c == '`').count();
                if backtick_count >= 3 {
                    in_code_block = true;
                    code_block_start = line_num;
                    code_block_backticks = backtick_count;
                    code_block_name = trimmed[backtick_count..].trim().to_string();
                    code_block_content.clear();
                }
            }
        } else {
            let closing = "`".repeat(code_block_backticks);
            if trimmed == closing || trimmed.starts_with(&closing) {
                in_code_block = false;

                if !code_block_name.is_empty() {
                    let name_parts: Vec<&str> = code_block_name.split_whitespace().collect();
                    let var_name = name_parts.first().unwrap_or(&"").to_string();
                    if !var_name.is_empty() {
                        local_values.insert(var_name.clone(), code_block_content.clone());
                        value_definitions.insert(var_name, (code_block_start, line_num));
                    }
                }

                code_block_name.clear();
                code_block_content.clear();
            } else {
                if !code_block_content.is_empty() {
                    code_block_content.push('\n');
                }
                code_block_content.push_str(line);
            }
        }
    }

    if in_code_block {
        let error = ParseError::with_range(
            code_block_start,
            1,
            3 + code_block_name.len(),
            format!(
                "Unclosed code block starting at line {}. Missing closing '{}' delimiter.",
                code_block_start,
                "`".repeat(code_block_backticks)
            ),
        )
        .with_code("E005")
        .with_suggestion(format!(
            "Add '{}' on a new line to close the code block.",
            "`".repeat(code_block_backticks)
        ));
        result.errors.push(error);
    }
}

fn validate_variable_references(
    line: &str,
    line_num: usize,
    merged_values: &HashMap<String, String>,
    result: &mut ValidationResult,
) {
    let var_pattern = regex::Regex::new(r"\{([a-zA-Z_][a-zA-Z0-9_\-.]*)\}").unwrap();

    for cap in var_pattern.captures_iter(line) {
        let full_match = cap.get(0).unwrap();
        let var_name = &cap[1];

        if line[..full_match.start()].ends_with('$') {
            continue;
        }

        if var_name.contains('.') {
            continue;
        }

        if !merged_values.contains_key(var_name) {
            let start_col = full_match.start() + 1;
            let end_col = full_match.end();

            let mut warning = ParseError::with_range(
                line_num,
                start_col,
                end_col,
                format!("Undefined variable reference: '{}'", var_name),
            )
            .with_severity(ParseErrorSeverity::Warning)
            .with_code("W001")
            .with_suggestion(format!(
                "Define the variable '{}' using a code block:\n```{}\nyour content here\n```",
                var_name, var_name
            ));

            let similar_vars: Vec<&String> = merged_values
                .keys()
                .filter(|k| k.to_lowercase().contains(&var_name.to_lowercase()))
                .collect();

            if !similar_vars.is_empty() {
                warning.suggestion = Some(format!(
                    "Did you mean one of these? {}. Or define a new variable '{}' using a code block.",
                    similar_vars
                        .iter()
                        .map(|s| format!("'{}'", s))
                        .collect::<Vec<_>>()
                        .join(", "),
                    var_name
                ));
            }

            result.warnings.push(warning);
        }
    }

    validate_parentheses_content(line, line_num, result);
}

fn validate_parentheses_content(line: &str, line_num: usize, result: &mut ValidationResult) {
    let paren_pattern = regex::Regex::new(r"://\(([^)]*)\)").unwrap();

    for cap in paren_pattern.captures_iter(line) {
        let content = &cap[1];
        let full_match = cap.get(0).unwrap();

        if content.contains(' ') && !content.starts_with('`') && !content.ends_with('`') {
            let proto_end = line[..full_match.start()]
                .rfind(char::is_whitespace)
                .map(|i| i + 1)
                .unwrap_or(0);
            let proto_part = &line[proto_end..full_match.end()];

            let start_col = full_match.start() + 4;
            let end_col = full_match.end() - 1;

            let warning = ParseError::with_range(
                line_num,
                start_col,
                end_col,
                format!(
                    "Parentheses content contains spaces: '{}'. This may cause parsing issues.",
                    content
                ),
            )
            .with_severity(ParseErrorSeverity::Warning)
            .with_code("W002")
            .with_suggestion(format!(
                "Use a block variable instead:\n1. Define: ```myVar\n{}\n```\n2. Use: {}://{{myVar}}",
                content,
                proto_part.split("://").next().unwrap_or("protocol")
            ));

            result.warnings.push(warning);
        }
    }
}

fn validate_protocol_values(line: &str, line_num: usize, result: &mut ValidationResult) {
    let protocol_pattern = regex::Regex::new(r"(\w+)://([^\s]+)").unwrap();

    for cap in protocol_pattern.captures_iter(line) {
        let protocol_name = &cap[1];
        let value = &cap[2];
        let value_start = cap.get(2).unwrap().start();
        let value_end = cap.get(2).unwrap().end();

        if let Some(error) =
            validate_single_protocol_value(protocol_name, value, line_num, value_start, value_end)
        {
            let is_duplicate = result.warnings.iter().any(|w| {
                w.line == line_num
                    && w.start_column == error.start_column
                    && w.end_column == error.end_column
            }) || result.errors.iter().any(|e| {
                e.line == line_num
                    && e.start_column == error.start_column
                    && e.end_column == error.end_column
            });

            if !is_duplicate {
                match error.severity {
                    ParseErrorSeverity::Error => result.errors.push(error),
                    _ => result.warnings.push(error),
                }
            }
        }
    }
}

fn validate_single_protocol_value(
    protocol_name: &str,
    value: &str,
    line_num: usize,
    value_start: usize,
    value_end: usize,
) -> Option<ParseError> {
    let clean_value = value
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim_start_matches('`')
        .trim_end_matches('`');

    let start_col = value_start + 1;
    let end_col = value_end;
    let lower_protocol = protocol_name.to_lowercase();

    match lower_protocol.as_str() {
        "statuscode" | "replacestatus" => {
            validate_status_code(clean_value, line_num, start_col, end_col)
        }
        "cache" => validate_cache_value(clean_value, line_num, start_col, end_col),
        "reqdelay" | "resdelay" => validate_delay_value(clean_value, line_num, start_col, end_col),
        "reqspeed" | "resspeed" => validate_speed_value(clean_value, line_num, start_col, end_col),
        "method" => validate_http_method(clean_value, line_num, start_col, end_col),
        "dns" => clean_value.split(',').find_map(|v| {
            crate::dns_endpoint::DnsServerType::validate(v.trim())
                .err()
                .map(|error| {
                    ParseError::with_range(line_num, start_col, end_col, error.to_string())
                        .with_code("E016")
                        .with_severity(ParseErrorSeverity::Error)
                })
        }),
        "host" | "xhost" | "hosts" | "tunnel" => {
            validate_host_port(clean_value, line_num, start_col, end_col)
        }
        // A-tier (Error): the value has a strong format contract; a malformed
        // value means the rule almost certainly does nothing at runtime.
        "redirect" => validate_redirect_url(clean_value, line_num, start_col, end_col),
        "proxy" | "socks" | "socks5" => {
            validate_proxy_url(clean_value, line_num, start_col, end_col)
        }
        "forwardedfor" | "responsefor" => {
            validate_ip_address(clean_value, line_num, start_col, end_col)
        }
        "auth" => validate_auth_value(clean_value, line_num, start_col, end_col),
        // B-tier (Warning): the value follows a convention; a deviation is
        // probably a mistake but is not guaranteed to break the rule.
        "reqtype" | "restype" => validate_content_type(clean_value, line_num, start_col, end_col),
        "reqcharset" | "rescharset" => validate_charset(clean_value, line_num, start_col, end_col),
        "reqreplace" | "resreplace" | "urlreplace" | "pathreplace" | "headerreplace" => {
            validate_replace_value(protocol_name, clean_value, line_num, start_col, end_col)
        }
        "urlparams" | "params" => {
            validate_kv_pairs(protocol_name, clean_value, line_num, start_col, end_col)
        }
        "reqheaders" | "resheaders" | "reqcookies" | "trailers" => {
            validate_header_json_value(protocol_name, clean_value, line_num, start_col, end_col)
        }
        "tlsoptions" => validate_tls_options(clean_value, line_num, start_col, end_col),
        "upstreamunsafessl" => validate_boolean_value(clean_value, line_num, start_col, end_col),
        // C-tier (Warning): light structural hint.
        "attachment" => validate_attachment(clean_value, line_num, start_col, end_col),
        "breakpoint" => validate_breakpoint(clean_value, line_num, start_col, end_col),
        // D-tier (no format check): the value is intentionally freeform and has
        // no machine-checkable contract, so any non-empty value is accepted
        // here (empty values are already rejected upstream by E014 where the
        // operator requires one). This explicitly covers the content / body /
        // header-injection operators (reqBody, resBody, resMerge, req/res
        // Prepend|Append, reqHeaders, resHeaders, req/resCookies, trailers,
        // html/js/css Append|Prepend|Body), the path / script / plugin
        // operators (file, tpl, rawfile, reqScript, resScript, decode, bp,
        // sniCallback) whose values may be a bare name OR a filesystem path,
        // and the remaining freeform operators (ua, referer, pac, skip,
        // urlParams already handled above). They are listed here as a single
        // documented arm so the classification is exhaustive on purpose.
        _ => {
            if clean_value.starts_with('{') && clean_value.ends_with('}') {
                return None;
            }
            None
        }
    }
}

fn validate_header_json_value(
    protocol_name: &str,
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    if !looks_like_json_object_value(value) {
        return None;
    }

    let json_for_validation = mask_unquoted_json_templates(value);
    let parsed = match serde_json::from_str::<serde_json::Value>(&json_for_validation) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Some(
                ParseError::with_range(
                    line_num,
                    start_col,
                    end_col,
                    format!(
                        "Invalid JSON object for {}: {}. Use valid JSON or header line format.",
                        protocol_name, error
                    ),
                )
                .with_severity(ParseErrorSeverity::Error)
                .with_code("E021")
                .with_suggestion(
                    "Use reqHeaders://{\"X-Env\":\"ppe\"} or a block value with lines like `X-Env: ppe`.",
                ),
            );
        }
    };

    let Some(obj) = parsed.as_object() else {
        return Some(
            ParseError::with_range(
                line_num,
                start_col,
                end_col,
                format!(
                    "Invalid JSON value for {}. Expected a JSON object.",
                    protocol_name
                ),
            )
            .with_severity(ParseErrorSeverity::Error)
            .with_code("E021")
            .with_suggestion("Use a JSON object such as {\"X-Env\":\"ppe\"}."),
        );
    };

    if obj.is_empty() {
        return Some(
            ParseError::with_range(
                line_num,
                start_col,
                end_col,
                format!(
                    "Invalid JSON object for {}. Expected at least one header or cookie key.",
                    protocol_name
                ),
            )
            .with_severity(ParseErrorSeverity::Error)
            .with_code("E021")
            .with_suggestion("Add at least one key/value pair, for example {\"X-Env\":\"ppe\"}."),
        );
    }

    if obj.values().any(|value| {
        matches!(
            value,
            serde_json::Value::Array(_) | serde_json::Value::Object(_)
        )
    }) {
        return Some(
            ParseError::with_range(
                line_num,
                start_col,
                end_col,
                format!(
                    "Invalid JSON object for {}. Header and cookie values must be strings, numbers, booleans, or null.",
                    protocol_name
                ),
            )
            .with_severity(ParseErrorSeverity::Error)
            .with_code("E021")
            .with_suggestion("Use scalar values only, for example {\"X-Env\":\"ppe\",\"X-Flag\":\"1\"}."),
        );
    }

    None
}

fn mask_unquoted_json_templates(value: &str) -> String {
    const TEMPLATE_PLACEHOLDER: &str = "\"__BIFROST_TEMPLATE__\"";

    let mut output = String::with_capacity(value.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut chars = value.char_indices().peekable();

    while let Some((index, character)) = chars.next() {
        if in_string {
            output.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }

        if character == '"' {
            in_string = true;
            output.push(character);
            continue;
        }

        if character == '$' && chars.peek().is_some_and(|(_, next)| *next == '{') {
            chars.next();
            let mut brace_depth = 1usize;
            for (_, template_character) in chars.by_ref() {
                match template_character {
                    '{' => brace_depth += 1,
                    '}' => {
                        brace_depth -= 1;
                        if brace_depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if brace_depth == 0 {
                output.push_str(TEMPLATE_PLACEHOLDER);
            } else {
                output.push_str(&value[index..]);
                break;
            }
            continue;
        }

        output.push(character);
    }

    output
}

fn looks_like_json_object_value(value: &str) -> bool {
    let value = value.trim();
    if !(value.starts_with('{') && value.ends_with('}')) {
        return false;
    }
    let inner = value[1..value.len() - 1].trim_start();
    inner.is_empty() || inner.starts_with('"') || inner.contains(':')
}

fn validate_status_code(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    match value.parse::<u16>() {
        Ok(code) if (100..600).contains(&code) => None,
        Ok(code) => Some(
            ParseError::with_range(line_num, start_col, end_col, format!("Invalid HTTP status code: {}. Status code must be between 100 and 599.", code))
                .with_severity(ParseErrorSeverity::Error)
                .with_code("E010")
                .with_suggestion("Common status codes: 200 (OK), 201 (Created), 204 (No Content), 301 (Moved), 302 (Found), 400 (Bad Request), 401 (Unauthorized), 403 (Forbidden), 404 (Not Found), 500 (Server Error)")
                .with_fixes(vec![
                    CodeFix { title: "Change to 200 (OK)".to_string(), range: Some((start_col, end_col)), new_text: "200".to_string() },
                    CodeFix { title: "Change to 404 (Not Found)".to_string(), range: Some((start_col, end_col)), new_text: "404".to_string() },
                    CodeFix { title: "Change to 500 (Server Error)".to_string(), range: Some((start_col, end_col)), new_text: "500".to_string() },
                ])
        ),
        Err(_) => Some(
            ParseError::with_range(line_num, start_col, end_col, format!("Invalid status code value: '{}'. Expected a number.", value))
                .with_severity(ParseErrorSeverity::Error)
                .with_code("E010")
                .with_suggestion("Status code must be a number between 100 and 599. Example: statusCode://200")
                .with_fixes(vec![
                    CodeFix { title: "Change to 200".to_string(), range: Some((start_col, end_col)), new_text: "200".to_string() },
                    CodeFix { title: "Change to 404".to_string(), range: Some((start_col, end_col)), new_text: "404".to_string() },
                ])
        ),
    }
}

fn validate_cache_value(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    let valid_keywords = ["no", "no-cache", "no-store"];
    if valid_keywords.contains(&value.to_lowercase().as_str()) {
        return None;
    }
    match value.parse::<u64>() {
        Ok(0) => Some(
            ParseError::with_range(line_num, start_col, end_col, "Cache duration cannot be 0. Use 'no' to disable caching.".to_string())
                .with_severity(ParseErrorSeverity::Warning)
                .with_code("E011")
                .with_suggestion("Use 'no' to disable caching, or specify seconds > 0. Example: cache://3600 (1 hour)")
        ),
        Ok(_) => None,
        Err(_) => Some(
            ParseError::with_range(line_num, start_col, end_col, format!("Invalid cache value: '{}'. Expected a number (seconds) or 'no'/'no-cache'/'no-store'.", value))
                .with_severity(ParseErrorSeverity::Error)
                .with_code("E011")
                .with_suggestion("Valid values: number (seconds), 'no', 'no-cache', 'no-store'. Example: cache://3600")
        ),
    }
}

fn validate_delay_value(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    match value.parse::<i64>() {
        Ok(ms) if ms >= 0 => None,
        Ok(ms) => Some(
            ParseError::with_range(line_num, start_col, end_col, format!("Delay cannot be negative: {}ms.", ms))
                .with_severity(ParseErrorSeverity::Error)
                .with_code("E012")
                .with_suggestion("Delay must be a non-negative number in milliseconds. Example: reqDelay://1000 (1 second)")
        ),
        Err(_) => Some(
            ParseError::with_range(line_num, start_col, end_col, format!("Invalid delay value: '{}'. Expected a number in milliseconds.", value))
                .with_severity(ParseErrorSeverity::Error)
                .with_code("E012")
                .with_suggestion("Delay must be a number in milliseconds. Example: reqDelay://500")
        ),
    }
}

fn validate_speed_value(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    match value.parse::<u64>() {
        Ok(0) => Some(
            ParseError::with_range(
                line_num,
                start_col,
                end_col,
                "Speed limit cannot be 0.".to_string(),
            )
            .with_severity(ParseErrorSeverity::Error)
            .with_code("E013")
            .with_suggestion(
                "Speed must be greater than 0 (KB per second). Example: reqSpeed://1024 (1 MB/s)",
            ),
        ),
        Ok(_) => None,
        Err(_) => Some(
            ParseError::with_range(
                line_num,
                start_col,
                end_col,
                format!(
                    "Invalid speed value: '{}'. Expected a number in KB per second.",
                    value
                ),
            )
            .with_severity(ParseErrorSeverity::Error)
            .with_code("E013")
            .with_suggestion(
                "Speed must be a positive number (KB per second). Example: resSpeed://10 (10 KB/s)",
            ),
        ),
    }
}

fn validate_http_method(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    let valid_methods = [
        "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT",
    ];
    if valid_methods.contains(&value.to_uppercase().as_str()) {
        None
    } else {
        Some(
            ParseError::with_range(
                line_num,
                start_col,
                end_col,
                format!("Unknown HTTP method: '{}'. ", value),
            )
            .with_severity(ParseErrorSeverity::Warning)
            .with_code("E015")
            .with_suggestion(format!(
                "Standard HTTP methods: {}. Example: method://POST",
                valid_methods.join(", ")
            )),
        )
    }
}

fn validate_ip_address(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    use std::net::IpAddr;
    if value.parse::<IpAddr>().is_ok() {
        None
    } else {
        Some(
            ParseError::with_range(
                line_num,
                start_col,
                end_col,
                format!("Invalid IP address: '{}'.", value),
            )
            .with_severity(ParseErrorSeverity::Error)
            .with_code("E016")
            .with_suggestion(
                "Expected a valid IPv4 (e.g., 192.168.1.1) or IPv6 (e.g., ::1) address.",
            ),
        )
    }
}

fn validate_host_port(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    use std::net::IpAddr;

    // A bare IP address (including IPv6 such as `::1` or `2001:db8::1`) carries
    // no explicit port and is always valid.
    if value.parse::<IpAddr>().is_ok() {
        return None;
    }

    // Determine the port segment while avoiding false positives on IPv6 hosts.
    let port_str = if let Some(rest) = value.strip_prefix('[') {
        // Bracketed IPv6, optionally followed by `:port`, e.g. `[::1]:8080`.
        // `[::1]` (no port) or malformed bracket: leave host parsing lenient.
        let pos = rest.find("]:")?;
        &rest[pos + 2..]
    } else if value.matches(':').count() > 1 {
        // Unbracketed value with multiple colons looks like a bare IPv6 host
        // without a port; stay lenient to avoid misreading a hextet as a port.
        return None;
    } else {
        let colon_pos = value.rfind(':')?;
        &value[colon_pos + 1..]
    };

    let invalid = |message: String| {
        Some(
            ParseError::with_range(line_num, start_col, end_col, message)
                .with_severity(ParseErrorSeverity::Error)
                .with_code("E017")
                .with_suggestion(
                    "Port must be a number between 1 and 65535. Example: host://example.com:8080",
                ),
        )
    };

    if port_str.is_empty() {
        return invalid("Missing port number after ':'.".to_string());
    }

    match port_str.parse::<u32>() {
        Ok(0) => invalid("Port number out of range: 0. Valid ports are 1-65535.".to_string()),
        Ok(port) if port > 65535 => invalid(format!(
            "Port number out of range: {}. Maximum is 65535.",
            port
        )),
        Ok(_) => None,
        Err(_) => invalid(format!("Invalid port number: '{}'.", port_str)),
    }
}

// Shared helper: validate the `host[:port]` part of a value that may carry an
// optional `scheme://` prefix and an optional `user:pass@` userinfo segment.
// Returns Some(error_message) when the port is present but malformed, or when
// the host is empty. Returns None when the shape is acceptable.
fn check_host_port_remainder(value: &str) -> Option<String> {
    use std::net::IpAddr;

    // Strip an optional `scheme://` prefix (e.g. `http://`, `socks5://`).
    let after_scheme = match value.find("://") {
        Some(pos) => &value[pos + 3..],
        None => value,
    };
    // Strip an optional `user:pass@` userinfo segment.
    let host_port = match after_scheme.rfind('@') {
        Some(pos) => &after_scheme[pos + 1..],
        None => after_scheme,
    };

    if host_port.is_empty() {
        return Some("Missing host. Expected host:port.".to_string());
    }

    // A bare IP (including IPv6) without a port is acceptable.
    if host_port.parse::<IpAddr>().is_ok() {
        return None;
    }

    let port_str = if let Some(rest) = host_port.strip_prefix('[') {
        let pos = rest.find("]:")?;
        &rest[pos + 2..]
    } else if host_port.matches(':').count() > 1 {
        // Looks like a bare IPv6 host without a port.
        return None;
    } else {
        let colon_pos = host_port.rfind(':')?;
        &host_port[colon_pos + 1..]
    };

    if port_str.is_empty() {
        return Some("Missing port number after ':'.".to_string());
    }
    match port_str.parse::<u32>() {
        Ok(0) => Some("Port number out of range: 0. Valid ports are 1-65535.".to_string()),
        Ok(port) if port > 65535 => Some(format!(
            "Port number out of range: {}. Maximum is 65535.",
            port
        )),
        Ok(_) => None,
        Err(_) => Some(format!("Invalid port number: '{}'.", port_str)),
    }
}

// A-tier (Error) ------------------------------------------------------------

// `redirect://` sends the client a Location. The value must be a URL: an
// absolute URL with a scheme (`https://new-site.com/`), a protocol-relative URL
// (`//host/path`), or an absolute path (`/path`). Anything else (a bare word)
// would produce a Location header the browser cannot resolve.
fn validate_redirect_url(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    if value.contains("://") || value.starts_with("//") || value.starts_with('/') {
        return None;
    }
    Some(
        ParseError::with_range(
            line_num,
            start_col,
            end_col,
            format!(
                "Invalid redirect target: '{}'. Expected a URL or absolute path.",
                value
            ),
        )
        .with_severity(ParseErrorSeverity::Error)
        .with_code("E018")
        .with_suggestion(
            "Use a full URL (https://example.com/), a protocol-relative URL (//example.com/), or an absolute path (/path). Example: redirect://https://new-site.com/",
        ),
    )
}

const INVALID_TUNNEL_TARGET: &str =
    "Invalid encrypted proxy target. Expected host:port?env=PROFILE without inline credentials.";

fn valid_tunnel_target(target: &str) -> bool {
    let Some((endpoint, profile)) = target.split_once("?env=") else {
        return false;
    };
    let Some((host, port)) = endpoint.rsplit_once(':') else {
        return false;
    };
    let valid_host = match url::Host::parse(host) {
        Ok(url::Host::Domain(_)) => {
            let host = host.strip_suffix('.').unwrap_or(host);
            host.len() <= 253
                && host.split('.').all(|label| {
                    (1..=63).contains(&label.len())
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                })
        }
        Ok(url::Host::Ipv4(_)) => host.parse::<std::net::Ipv4Addr>().is_ok(),
        Ok(url::Host::Ipv6(_)) => true,
        Err(_) => false,
    };
    valid_host
        && port.bytes().all(|c| c.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
        && valid_proxy_profile_name(profile)
}

fn valid_proxy_profile_name(profile: &str) -> bool {
    !profile.is_empty()
        && profile
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

fn nested_proxy_scheme(value: &str) -> Option<(&'static str, &str)> {
    let (scheme, target) = value.split_once("://")?;
    let scheme = if scheme.eq_ignore_ascii_case("https") {
        "https"
    } else {
        Protocol::encrypted_proxy_scheme(scheme)?
    };
    Some((scheme, target))
}

fn proxy_value(name: &str, value: String) -> Result<String> {
    let Some((scheme, target)) = Protocol::encrypted_proxy_scheme(name)
        .map(|scheme| (scheme, value.as_str()))
        .or_else(|| nested_proxy_scheme(&value))
    else {
        return Ok(value);
    };
    if scheme != "https" && !valid_tunnel_target(target) {
        return Err(BifrostError::Parse(INVALID_TUNNEL_TARGET.into()));
    }
    if target.trim().is_empty() {
        return Err(BifrostError::Parse(format!(
            "Empty value for protocol '{name}'"
        )));
    }
    Ok(format!("{scheme}://{target}"))
}

// `proxy://`, `socks://`, `socks5://` forward through an upstream proxy. The
// value is `host:port`, optionally prefixed with a scheme and/or `user:pass@`.
fn validate_proxy_url(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    let authority = value
        .split_once('?')
        .map_or(value, |(authority, _)| authority);
    check_host_port_remainder(authority).map(|message| {
        ParseError::with_range(
            line_num,
            start_col,
            end_col,
            format!("Invalid proxy target. {message}"),
        )
        .with_severity(ParseErrorSeverity::Error)
        .with_code("E019")
        .with_suggestion(
            "Expected host:port, optionally with a scheme and credentials. Example: proxy://127.0.0.1:8888 or proxy://user:pass@127.0.0.1:8888",
        )
    })
}

// `auth://` injects an Authorization header from `user:password`. Without a
// colon there is no password separator and the value is meaningless.
fn validate_auth_value(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    if value.contains(':') {
        return None;
    }
    Some(
        ParseError::with_range(
            line_num,
            start_col,
            end_col,
            format!("Invalid auth value: '{}'. Expected 'user:password'.", value),
        )
        .with_severity(ParseErrorSeverity::Error)
        .with_code("E020")
        .with_suggestion("Provide credentials as user:password. Example: auth://admin:secret"),
    )
}

// B-tier (Warning) ----------------------------------------------------------

// `reqType://` / `resType://` set a Content-Type. A MIME type is `type/subtype`
// (optionally with parameters). Missing the slash is almost always a mistake,
// but the proxy will still set whatever string is given, so this is a warning.
fn validate_content_type(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    // Allow shorthand keywords that the runtime expands (e.g. `json`, `html`).
    let known_short = ["json", "html", "xml", "text", "js", "css", "form", "plain"];
    if known_short.contains(&value.to_lowercase().as_str()) {
        return None;
    }
    let main = value.split(';').next().unwrap_or(value).trim();
    if main.contains('/') && !main.starts_with('/') && !main.ends_with('/') {
        return None;
    }
    Some(
        ParseError::with_range(
            line_num,
            start_col,
            end_col,
            format!(
                "Suspicious Content-Type: '{}'. Expected 'type/subtype'.",
                value
            ),
        )
        .with_severity(ParseErrorSeverity::Warning)
        .with_code("W005")
        .with_suggestion(
            "A MIME type looks like type/subtype. Example: reqType://application/json",
        ),
    )
}

// `reqCharset://` / `resCharset://` set a charset token, which is a single
// token of letters, digits and the separators `- _ .` (e.g. `utf-8`, `gbk`,
// `iso-8859-1`). Stray punctuation is almost certainly a mistake.
fn validate_charset(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    Some(
        ParseError::with_range(
            line_num,
            start_col,
            end_col,
            format!(
                "Invalid charset: '{}'. Expected a charset token like utf-8.",
                value
            ),
        )
        .with_severity(ParseErrorSeverity::Warning)
        .with_code("W006")
        .with_suggestion("Example: resCharset://utf-8"),
    )
}

// `reqReplace://`, `resReplace://`, `urlReplace://`, `pathReplace://`,
// `headerReplace://` use a `/old/new/` substitution form. Without a `/`
// separator the value cannot describe a substitution.
fn validate_replace_value(
    protocol_name: &str,
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    if value.contains('/') {
        return None;
    }
    Some(
        ParseError::with_range(
            line_num,
            start_col,
            end_col,
            format!(
                "Invalid {} value: '{}'. Expected an /old/new/ substitution.",
                protocol_name, value
            ),
        )
        .with_severity(ParseErrorSeverity::Warning)
        .with_code("W007")
        .with_suggestion("Use /old/new/ to substitute text. Example: resReplace://old/new/"),
    )
}

// `urlParams://`, `params://` carry `key=value` pairs joined by `&`. A segment
// without `=` is most likely a typo.
fn validate_kv_pairs(
    protocol_name: &str,
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    let has_bad_segment = value
        .split('&')
        .filter(|s| !s.is_empty())
        .any(|seg| !seg.contains('='));
    if !has_bad_segment {
        return None;
    }
    Some(
        ParseError::with_range(
            line_num,
            start_col,
            end_col,
            format!(
                "Invalid {} value: '{}'. Expected key=value pairs joined by '&'.",
                protocol_name, value
            ),
        )
        .with_severity(ParseErrorSeverity::Warning)
        .with_code("W008")
        .with_suggestion("Example: urlParams://(key=value&key2=value2)"),
    )
}

// `tlsOptions://` carries `key=value` pairs (e.g. `minVersion=TLSv1.2`). A
// segment without `=` is almost certainly malformed.
fn validate_tls_options(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    let has_bad_segment = value
        .split('&')
        .filter(|s| !s.is_empty())
        .any(|seg| !seg.contains('='));
    if !has_bad_segment {
        return None;
    }
    Some(
        ParseError::with_range(
            line_num,
            start_col,
            end_col,
            format!(
                "Invalid tlsOptions value: '{}'. Expected key=value options.",
                value
            ),
        )
        .with_severity(ParseErrorSeverity::Warning)
        .with_code("W009")
        .with_suggestion(
            "Use key=value options joined by '&'. Example: tlsOptions://minVersion=TLSv1.2",
        ),
    )
}

// `upstreamUnsafeSSL://` is a boolean toggle.
fn validate_boolean_value(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    let v = value.to_lowercase();
    if matches!(v.as_str(), "true" | "false" | "1" | "0" | "yes" | "no") {
        return None;
    }
    Some(
        ParseError::with_range(
            line_num,
            start_col,
            end_col,
            format!(
                "Invalid boolean value: '{}'. Expected true or false.",
                value
            ),
        )
        .with_severity(ParseErrorSeverity::Warning)
        .with_code("W010")
        .with_suggestion("Use true or false. Example: upstreamUnsafeSSL://true"),
    )
}

// C-tier (Warning) ----------------------------------------------------------

// `attachment://` sets a Content-Disposition download filename. A path
// separator in a filename is suspicious (the browser only uses the basename).
fn validate_attachment(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    if !value.contains('/') && !value.contains('\\') {
        return None;
    }
    Some(
        ParseError::with_range(
            line_num,
            start_col,
            end_col,
            format!(
                "Suspicious attachment filename: '{}'. A download filename should not contain path separators.",
                value
            ),
        )
        .with_severity(ParseErrorSeverity::Warning)
        .with_code("W011")
        .with_suggestion("Provide a bare filename. Example: attachment://report.pdf"),
    )
}

// `breakpoint://` accepts request / response / both (or empty for both).
fn validate_breakpoint(
    value: &str,
    line_num: usize,
    start_col: usize,
    end_col: usize,
) -> Option<ParseError> {
    let v = value.to_lowercase();
    if v.is_empty() || matches!(v.as_str(), "request" | "response" | "both" | "req" | "res") {
        return None;
    }
    Some(
        ParseError::with_range(
            line_num,
            start_col,
            end_col,
            format!(
                "Invalid breakpoint value: '{}'. Expected request, response, or both.",
                value
            ),
        )
        .with_severity(ParseErrorSeverity::Warning)
        .with_code("W012")
        .with_suggestion("Use request, response, or both. Example: breakpoint://request"),
    )
}

// Control statements and unresolved set references must never act as a
// catch-all matcher. The runtime replaces only declared set references.
struct Declaration;
impl crate::matcher::Matcher for Declaration {
    fn matches(&self, _: &str, _: &str, _: &str) -> crate::matcher::MatchResult {
        crate::matcher::MatchResult::not_matched()
    }
    fn is_negated(&self) -> bool {
        false
    }
    fn priority(&self) -> i32 {
        0
    }
}

fn network_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

const INVALID_FEATURE_SWITCH: &str =
    "Expected a standalone switch for processInfo, sniff, subscription or autoSelect";

fn parse_declaration(parts: &[String], line: &str) -> Result<Option<Rule>> {
    let err = || BifrostError::Parse("Invalid standalone network directive, name, or value".into());
    let Some((index, protocol, value)) = parts.iter().enumerate().find_map(|(i, part)| {
        let (op, value) = part.split_once("://")?;
        let protocol = Protocol::parse(op)?;
        matches!(
            protocol,
            Protocol::Enable | Protocol::Disable | Protocol::Node | Protocol::Subscribe
        )
        .then_some((i, protocol, value))
    }) else {
        return Ok(None);
    };
    let name = match protocol {
        Protocol::Enable | Protocol::Disable => {
            if parts.len() != 1
                || !value
                    .split([',', '|'])
                    .all(|v| matches!(v, "processInfo" | "sniff" | "autoSelect" | "subscription"))
            {
                return Err(BifrostError::Parse(INVALID_FEATURE_SWITCH.into()));
            }
            ""
        }
        _ => {
            if index != 1 || parts.len() != 2 || !network_name(&parts[0]) {
                return Err(err());
            }
            if protocol == Protocol::Node {
                let Some((scheme, endpoint)) = value.split_once("://") else {
                    return Err(err());
                };
                let valid = match scheme {
                    "trojan" | "shadowsocks" => valid_tunnel_target(endpoint),
                    "http" | "https" => url::Url::parse(value).is_ok_and(|url| {
                        url.host().is_some()
                            && url.port() != Some(0)
                            && url.path() == "/"
                            && url.query().is_none_or(|query| {
                                query
                                    .strip_prefix("env=")
                                    .is_some_and(valid_proxy_profile_name)
                            })
                            && url.fragment().is_none()
                            && url.username().is_empty()
                            && url.password().is_none()
                    }),
                    _ => false,
                };
                if !valid {
                    return Err(BifrostError::Parse(INVALID_TUNNEL_TARGET.into()));
                }
            } else {
                let (src, interval) = value.rsplit_once("|").unwrap_or((value, "3600"));
                let url = url::Url::parse(src).map_err(|_| err())?;
                let local = matches!(url.host(),Some(url::Host::Ipv4(ip)) if ip.is_loopback())
                    || matches!(url.host(),Some(url::Host::Ipv6(ip)) if ip.is_loopback());
                if (url.scheme() != "https" && !(local && url.scheme() == "http"))
                    || url.host().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.fragment().is_some()
                    || url.port() == Some(0)
                    || !interval
                        .parse::<u64>()
                        .is_ok_and(|n| (if local { 2 } else { 60 }..=86400).contains(&n))
                {
                    return Err(err());
                }
            }
            parts[0].as_str()
        }
    };
    Ok(Some(Rule::new(
        name.into(),
        Arc::new(Declaration),
        protocol,
        value.into(),
        line.into(),
    )))
}

fn parse_line_with_values(line: &str, values: &HashMap<String, String>) -> Result<Vec<Rule>> {
    let line = line.trim();

    if line.is_empty() || line.starts_with('#') {
        return Ok(vec![]);
    }

    // Keep the author-written form before inline `{value}` references are
    // expanded. The empty-value (E014) check below must judge what the author
    // typed, not the runtime expansion result.
    let authored_line = line;

    let line = expand_inline_values(line, values);

    let parts = split_rule_parts(&line);
    if parts.is_empty() {
        return Ok(vec![]);
    }

    if let Some(declaration) = parse_declaration(&parts, &line)? {
        return Ok(vec![declaration]);
    }

    let (patterns, mut protocol_values, include_filters, exclude_filters, line_props) =
        extract_pattern_and_protocols(&parts)?;

    // An unknown / mistyped `<scheme>://` op must always be surfaced as E002,
    // even when the same line still carries another valid protocol. Otherwise a
    // typo such as `host://127.0.0.1:3000 htp://x` would be silently accepted
    // with the bad op swallowed as a pattern. Detect it up front, before
    // deciding how to treat lines that ended up with no recognised protocol.
    if let Some(scheme) = patterns.iter().find_map(|p| unknown_protocol_scheme(p)) {
        return Err(BifrostError::Parse(format!(
            "Unknown protocol '{}'",
            scheme
        )));
    }

    if protocol_values.is_empty() {
        let has_url_pattern = patterns.iter().any(|p| {
            p.starts_with("http://")
                || p.starts_with("https://")
                || p.starts_with("ws://")
                || p.starts_with("wss://")
                || HOST_PORT_REGEX.is_match(p)
        });
        if has_url_pattern {
            protocol_values.push((Protocol::Passthrough, String::new()));
        } else {
            // No valid protocol on the line and no URL-style pattern to imply a
            // passthrough. The unknown-scheme case is already handled above, so
            // this is a genuinely missing protocol, surfaced as E001.
            return Err(BifrostError::Parse(format!(
                "No protocol found in rule: {}",
                line
            )));
        }
    }

    // Reject operators that require a value but were authored with an empty one
    // (e.g. `reqHeaders://`, `redirect://`, `file://`). An empty value means the
    // op silently does nothing at runtime, which is equivalent to the rule not
    // taking effect, so it must not be saved. Switch / control ops that are
    // meaningful on their own (passthrough, delete, tlsIntercept, ...) are
    // allow-listed via `protocol_requires_value`.
    //
    // The check judges the AUTHORED form (before `{value}` expansion): a
    // data-driven reference such as `resBody://{emptyValue}` is legitimate
    // Whistle behaviour even when the referenced value resolves to empty at
    // runtime, so only a literally empty operator must be rejected.
    let authored_parts = split_rule_parts(authored_line);
    if let Ok((_, authored_protocol_values, _, _, _)) =
        extract_pattern_and_protocols(&authored_parts)
    {
        if let Some((protocol, _)) = authored_protocol_values
            .iter()
            .find(|(protocol, value)| protocol_requires_value(*protocol) && value.trim().is_empty())
        {
            return Err(BifrostError::Parse(format!(
                "Empty value for protocol '{}'",
                protocol.to_str()
            )));
        }
    }

    let mut rules = Vec::new();
    for pattern in patterns {
        let matcher: Arc<dyn crate::matcher::Matcher> =
            if let Some(name) = pattern.strip_prefix("set://") {
                if !network_name(name) {
                    return Err(BifrostError::Parse("Invalid set name".into()));
                }
                Arc::new(Declaration)
            } else {
                Arc::from(parse_pattern(&pattern).map_err(|e| {
                    BifrostError::Parse(format!("Invalid pattern '{}': {}", pattern, e))
                })?)
            };
        for (protocol, value) in &protocol_values {
            if *protocol == Protocol::Select && !network_name(value) {
                return Err(BifrostError::Parse("Invalid selection group".into()));
            }
            let rule = Rule::new(
                pattern.clone(),
                Arc::clone(&matcher),
                *protocol,
                value.clone(),
                line.clone(),
            )
            .with_line_props(line_props.clone())
            .with_include_filters(include_filters.clone())
            .with_exclude_filters(exclude_filters.clone());
            rules.push(rule);
        }
    }

    Ok(rules)
}

fn parse_rules_with_values(text: &str, values: &HashMap<String, String>) -> Result<Vec<Rule>> {
    let mut merged_values = values.clone();
    let text = extract_markdown_value_blocks(text, &mut merged_values);

    let mut rules = Vec::new();
    let mut current_line = String::new();
    let mut start_line_num = 1;
    let mut in_line_block = false;
    let mut line_block_content = String::new();
    let mut line_block_start = 1;

    for (line_num, line) in text.lines().enumerate() {
        let line_num = line_num + 1;
        let trimmed = line.trim();

        if in_line_block {
            if trimmed == "`" {
                in_line_block = false;
                let block_line =
                    normalize_line_block_tokens(&line_block_content.trim().replace('\n', " "));
                let parsed = parse_line_with_values(&block_line, &merged_values)?;
                for mut rule in parsed {
                    rule.line = Some(line_block_start);
                    rules.push(rule);
                }
                line_block_content.clear();
            } else {
                line_block_content.push_str(trimmed);
                line_block_content.push('\n');
            }
            continue;
        }

        if trimmed.starts_with("line`") {
            in_line_block = true;
            line_block_start = line_num;
            let after_marker = trimmed.strip_prefix("line`").unwrap_or("");
            if !after_marker.is_empty() {
                line_block_content.push_str(after_marker);
                line_block_content.push('\n');
            }
            continue;
        }

        if let Some(stripped) = trimmed.strip_suffix('\\') {
            if current_line.is_empty() {
                start_line_num = line_num;
            }
            current_line.push_str(stripped);
            current_line.push(' ');
            continue;
        }

        if !current_line.is_empty() {
            current_line.push_str(trimmed);
            let parsed = parse_line_with_values(&current_line, &merged_values)?;
            for mut rule in parsed {
                rule.line = Some(start_line_num);
                rules.push(rule);
            }
            current_line.clear();
        } else {
            let parsed = parse_line_with_values(trimmed, &merged_values)?;
            for mut rule in parsed {
                rule.line = Some(line_num);
                rules.push(rule);
            }
        }
    }

    if !current_line.is_empty() {
        let parsed = parse_line_with_values(&current_line, &merged_values)?;
        for mut rule in parsed {
            rule.line = Some(start_line_num);
            rules.push(rule);
        }
    }

    if in_line_block && !line_block_content.is_empty() {
        let block_line = normalize_line_block_tokens(&line_block_content.trim().replace('\n', " "));
        let parsed = parse_line_with_values(&block_line, &merged_values)?;
        for mut rule in parsed {
            rule.line = Some(line_block_start);
            rules.push(rule);
        }
    }

    Ok(rules)
}

fn parse_rules_tolerant_with_values(text: &str, values: &HashMap<String, String>) -> ParseResult {
    let mut merged_values = values.clone();
    let text = extract_markdown_value_blocks(text, &mut merged_values);

    let mut result = ParseResult::default();
    let mut current_line = String::new();
    let mut start_line_num = 1;
    let mut in_line_block = false;
    let mut line_block_content = String::new();
    let mut line_block_start = 1;

    let try_parse_line = |line_content: &str, line_num: usize, result: &mut ParseResult| {
        match parse_line_with_values(line_content, &merged_values) {
            Ok(parsed) => {
                for mut rule in parsed {
                    rule.line = Some(line_num);
                    result.rules.push(rule);
                }
            }
            Err(e) => {
                let trimmed = line_content.trim();
                if !trimmed.is_empty() && !trimmed.starts_with('#') {
                    let error = create_detailed_parse_error(line_num, line_content, &e);
                    result.errors.push(error);
                }
            }
        }
    };

    for (line_num, line) in text.lines().enumerate() {
        let line_num = line_num + 1;
        let trimmed = line.trim();

        if in_line_block {
            if trimmed == "`" {
                in_line_block = false;
                let block_line =
                    normalize_line_block_tokens(&line_block_content.trim().replace('\n', " "));
                try_parse_line(&block_line, line_block_start, &mut result);
                line_block_content.clear();
            } else {
                line_block_content.push_str(trimmed);
                line_block_content.push('\n');
            }
            continue;
        }

        if trimmed.starts_with("line`") {
            in_line_block = true;
            line_block_start = line_num;
            let after_marker = trimmed.strip_prefix("line`").unwrap_or("");
            if !after_marker.is_empty() {
                line_block_content.push_str(after_marker);
                line_block_content.push('\n');
            }
            continue;
        }

        if let Some(stripped) = trimmed.strip_suffix('\\') {
            if current_line.is_empty() {
                start_line_num = line_num;
            }
            current_line.push_str(stripped);
            current_line.push(' ');
            continue;
        }

        if !current_line.is_empty() {
            current_line.push_str(trimmed);
            try_parse_line(&current_line, start_line_num, &mut result);
            current_line.clear();
        } else {
            try_parse_line(trimmed, line_num, &mut result);
        }
    }

    if !current_line.is_empty() {
        try_parse_line(&current_line, start_line_num, &mut result);
    }

    if in_line_block && !line_block_content.is_empty() {
        let block_line = normalize_line_block_tokens(&line_block_content.trim().replace('\n', " "));
        try_parse_line(&block_line, line_block_start, &mut result);
    }

    result
}

fn extract_markdown_value_blocks(text: &str, values: &mut HashMap<String, String>) -> String {
    if !text.contains("```") {
        return text.to_string();
    }

    let mut result = String::new();
    let mut chars = text.chars().peekable();
    let mut line_start = true;

    while let Some(c) = chars.next() {
        if line_start && c == '`' {
            let mut backtick_count = 1;
            while chars.peek() == Some(&'`') {
                chars.next();
                backtick_count += 1;
            }

            if backtick_count >= 3 {
                let mut lines_consumed = 1;

                while chars.peek() == Some(&' ') || chars.peek() == Some(&'\t') {
                    chars.next();
                }

                let mut key = String::new();
                while let Some(&ch) = chars.peek() {
                    if ch == '\n' || ch == '\r' {
                        break;
                    }
                    if ch.is_whitespace() {
                        break;
                    }
                    key.push(chars.next().unwrap());
                }

                while let Some(&ch) = chars.peek() {
                    if ch == '\n' || ch == '\r' {
                        break;
                    }
                    chars.next();
                }
                if chars.peek() == Some(&'\r') {
                    chars.next();
                }
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }

                let mut content = String::new();
                let closing_pattern: String = "`".repeat(backtick_count);

                loop {
                    let mut line = String::new();
                    let mut at_eol = false;

                    while let Some(&ch) = chars.peek() {
                        if ch == '\n' || ch == '\r' {
                            at_eol = true;
                            break;
                        }
                        line.push(chars.next().unwrap());
                    }

                    let trimmed = line.trim();
                    if trimmed == closing_pattern || trimmed.starts_with(&closing_pattern) {
                        lines_consumed += 1;
                        if chars.peek() == Some(&'\r') {
                            chars.next();
                        }
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                        break;
                    }

                    lines_consumed += 1;

                    if !content.is_empty() {
                        content.push('\n');
                    }
                    content.push_str(&line);

                    if at_eol {
                        if chars.peek() == Some(&'\r') {
                            chars.next();
                        }
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                    }

                    if chars.peek().is_none() {
                        break;
                    }
                }

                if !key.is_empty() {
                    values.insert(key, content);
                }

                for _ in 0..lines_consumed {
                    result.push('\n');
                }

                line_start = true;
                continue;
            } else {
                for _ in 0..backtick_count {
                    result.push('`');
                }
                line_start = false;
                continue;
            }
        }

        result.push(c);
        line_start = c == '\n';
    }

    result
}

fn create_detailed_parse_error(
    line_num: usize,
    line_content: &str,
    error: &BifrostError,
) -> ParseError {
    let error_msg = error.to_string();
    let trimmed = line_content.trim();
    let leading_spaces = line_content.len() - line_content.trim_start().len();

    if matches!(error, BifrostError::Parse(msg) if msg == INVALID_FEATURE_SWITCH) {
        return ParseError::new(line_num, trimmed, &error_msg)
            .with_code("E022")
            .with_suggestion("Write enable://processInfo or disable://processInfo on its own line without a matcher. Separate multiple feature names with commas or pipes.");
    }

    if matches!(error, BifrostError::Parse(msg) if msg == INVALID_TUNNEL_TARGET) {
        return ParseError::new(line_num, trimmed, &error_msg).with_code("E019");
    }

    if error_msg.contains("No protocol found") {
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() >= 2 {
            let second_part = parts[1];
            let second_start = line_content.find(second_part).unwrap_or(0) + 1;
            let second_end = second_start + second_part.len();

            return ParseError::with_range(line_num, second_start, second_end, &error_msg)
                .with_code("E001")
                .with_suggestion(format!(
                    "Add a protocol prefix like 'http://', 'host://', or use 'passthrough://' for direct forwarding. Example: '{} http://localhost:8000/' or '{} passthrough://'",
                    parts[0], parts[0]
                ));
        }
        return ParseError::new(line_num, trimmed, &error_msg)
            .with_code("E001")
            .with_suggestion(
                "Rule format: <pattern> <protocol>://<target>. Example: 'example.com http://localhost:8000/'",
            );
    }

    if error_msg.contains("Unknown protocol") {
        // The error carries the offending scheme as `Unknown protocol '<name>'`.
        // Locate that `<name>://` token in the line so the range points at the
        // protocol op rather than the (whole-line) start.
        let proto = error_msg
            .split('\'')
            .nth(1)
            .map(|s| s.to_string())
            .or_else(|| {
                PROTOCOL_REGEX
                    .captures(trimmed)
                    .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
            })
            .unwrap_or_default();

        if !proto.is_empty() {
            let needle = format!("{}://", proto);
            let proto_start = trimmed.find(&needle).unwrap_or(0);
            let start_col = leading_spaces + proto_start + 1;
            let end_col = start_col + proto.len() + 3;

            return ParseError::with_range(line_num, start_col, end_col, &error_msg)
                .with_code("E002")
                .with_suggestion(format!(
                    "Unknown protocol '{}'. Supported protocols: http, https, host, file, redirect, rewrite, reqHeaders, resHeaders, reqBody, resBody, statusCode, passthrough, tlsIntercept, tlsPassthrough, tunnel, ws, wss, etc.",
                    proto
                ));
        }
    }

    if error_msg.contains("Empty value for protocol") {
        // The error carries the offending protocol as `Empty value for protocol
        // '<name>'`. Point the range at that `<name>://` op so the editor marks
        // the empty operator rather than the whole line.
        let proto = error_msg
            .split('\'')
            .nth(1)
            .map(|s| s.to_string())
            .unwrap_or_default();
        if !proto.is_empty() {
            let needle = format!("{}://", proto);
            let proto_start = trimmed.find(&needle).unwrap_or(0);
            let start_col = leading_spaces + proto_start + 1;
            let end_col = start_col + proto.len() + 3;
            return ParseError::with_range(line_num, start_col, end_col, &error_msg)
                .with_code("E014")
                .with_suggestion(format!(
                    "Operator '{proto}://' needs a value; an empty value has no effect. Add a value (e.g. '{proto}://<value>') or remove the operator."
                ));
        }
        return ParseError::new(line_num, trimmed, &error_msg)
            .with_code("E014")
            .with_suggestion(
                "This operator needs a value; an empty value has no effect. Add a value or remove the operator.",
            );
    }
    if error_msg.contains("No pattern found") {
        return ParseError::new(line_num, trimmed, &error_msg)
            .with_code("E003")
            .with_suggestion(
                "Rule must start with a pattern (domain, URL path, or regex). Example: 'example.com http://localhost:8000/'",
            );
    }

    if error_msg.contains("Invalid regex") {
        if let Some(start) = trimmed.find('/') {
            if let Some(end) = trimmed[start + 1..].find('/') {
                let regex_end = start + end + 2;
                return ParseError::with_range(
                    line_num,
                    leading_spaces + start + 1,
                    leading_spaces + regex_end + 1,
                    &error_msg,
                )
                .with_code("E004")
                .with_suggestion("Check regex syntax. Common issues: unescaped special characters, unbalanced parentheses, invalid quantifiers.");
            }
        }
    }

    ParseError::new(line_num, trimmed, &error_msg)
        .with_code("E000")
        .with_suggestion("Check rule syntax. Format: <pattern> <protocol>://<value>")
}

fn expand_inline_values(line: &str, values: &HashMap<String, String>) -> String {
    let mut result = line.to_string();
    let max_iterations = 10;

    for _ in 0..max_iterations {
        let mut changed = false;
        let current = result.clone();

        for caps in INLINE_VALUES_REGEX.captures_iter(&current) {
            let full_match = caps.get(0).unwrap().as_str();
            let match_start = caps.get(0).unwrap().start();

            if match_start > 0 && current.as_bytes()[match_start - 1] == b'$' {
                continue;
            }

            // Script and source-aware key/value references must survive parsing.
            // The resolver needs the authored source kind to avoid treating an
            // ampersand from a referenced value as inline separator syntax.
            let prefix = &current[..match_start];
            if [
                "reqScript://",
                "resScript://",
                "resStreamScript://",
                "reqHeaders://",
                "resHeaders://",
                "reqCookies://",
                "resCookies://",
                "trailers://",
            ]
            .iter()
            .any(|protocol| prefix.ends_with(protocol))
            {
                continue;
            }

            let key = caps.get(1).unwrap().as_str();

            if let Some(value) = values.get(key) {
                if value.contains('\n') || value.contains('\r') {
                    continue;
                }
                let replacement = if value.contains(' ') || value.contains('\t') {
                    format!("`{}`", value)
                } else {
                    value.clone()
                };
                result = result.replacen(full_match, &replacement, 1);
                changed = true;
            }
        }

        if !changed {
            break;
        }
    }

    result
}

fn split_rule_parts(line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_regex = false;
    let mut in_backtick = false;
    let mut brace_depth = 0;
    let mut paren_depth = 0;
    let mut prev_char: Option<char> = None;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '`' if !in_regex => {
                in_backtick = !in_backtick;
                current.push(c);
            }
            // A leading `//` is the protocol-relative scheme prefix ("match all
            // protocols", e.g. `//*.example.com`), NOT an (empty) regex. Only treat
            // a leading `/` as the start of a `/regex/` token when it is not `//`.
            '/' if !in_regex
                && !in_backtick
                && current.is_empty()
                && brace_depth == 0
                && paren_depth == 0
                && chars.peek() != Some(&'/') =>
            {
                in_regex = true;
                current.push(c);
            }
            '/' if in_regex && prev_char != Some('\\') => {
                current.push(c);
                if let Some(&next) = chars.peek() {
                    if next == 'i' {
                        current.push(chars.next().unwrap());
                    }
                }
                if !current.is_empty() {
                    parts.push(current.clone());
                    current.clear();
                }
                in_regex = false;
            }
            '{' if !in_regex && !in_backtick => {
                brace_depth += 1;
                current.push(c);
            }
            '}' if !in_regex && !in_backtick && brace_depth > 0 => {
                brace_depth -= 1;
                current.push(c);
            }
            '(' if !in_regex && !in_backtick => {
                paren_depth += 1;
                current.push(c);
            }
            ')' if !in_regex && !in_backtick && paren_depth > 0 => {
                paren_depth -= 1;
                current.push(c);
            }
            ' ' | '\t' if !in_regex && !in_backtick && brace_depth == 0 && paren_depth == 0 => {
                if !current.is_empty() {
                    parts.push(current.clone());
                    current.clear();
                }
            }
            _ => {
                current.push(c);
            }
        }
        prev_char = Some(c);
    }

    if !current.is_empty() {
        parts.push(current);
    }

    let mut merged = Vec::new();
    for part in parts {
        let should_merge = merged.last().is_some_and(|previous: &String| {
            previous.contains("://") && !looks_like_rule_part(&part)
        });

        if should_merge {
            if let Some(previous) = merged.last_mut() {
                previous.push(' ');
                previous.push_str(&part);
            }
        } else {
            merged.push(part);
        }
    }

    merged
}

fn looks_like_rule_part(part: &str) -> bool {
    let trimmed = part.trim();
    if trimmed.is_empty() {
        return false;
    }

    if trimmed.starts_with('/') {
        return true;
    }

    if trimmed.contains("://")
        || trimmed.starts_with('*')
        || trimmed.starts_with('!')
        || trimmed.starts_with('^')
        || trimmed.starts_with('$')
        || HOST_PORT_REGEX.is_match(trimmed)
        || is_bare_host_target_with_path(trimmed)
    {
        return true;
    }

    looks_like_host_pattern(trimmed)
}

fn looks_like_host_pattern(part: &str) -> bool {
    if part.eq_ignore_ascii_case("localhost") {
        return true;
    }

    if part.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }

    DOMAIN_LIKE_PATTERN_REGEX.is_match(part)
}

fn has_path_like_component(part: &str) -> bool {
    let rest = if let Some(idx) = part.find("://") {
        &part[idx + 3..]
    } else {
        part
    };

    rest.contains('/') || rest.contains('?') || rest.contains('#')
}

fn is_target_address(value: &str) -> bool {
    let host_part = if let Some(idx) = value.find('/') {
        &value[..idx]
    } else {
        value
    };
    let host_without_port = if let Some(idx) = host_part.rfind(':') {
        &host_part[..idx]
    } else {
        host_part
    };
    host_without_port == "localhost"
        || host_without_port.starts_with("127.")
        || host_without_port
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.')
        || host_without_port.starts_with('[')
}

fn urls_match_for_passthrough(pattern_url: &str, target_url: &str) -> bool {
    let normalize = |url: &str| -> String {
        let url = url.trim_end_matches('/');
        url.to_lowercase()
    };
    normalize(pattern_url) == normalize(target_url)
}

fn check_passthrough_without_protocol(part: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }

    for pattern in patterns {
        let protocol_prefix = if pattern.starts_with("https://") {
            Some("https://")
        } else if pattern.starts_with("http://") {
            Some("http://")
        } else if pattern.starts_with("wss://") {
            Some("wss://")
        } else if pattern.starts_with("ws://") {
            Some("ws://")
        } else {
            None
        };

        if let Some(prefix) = protocol_prefix {
            let reconstructed_url = format!("{}{}", prefix, part);
            if urls_match_for_passthrough(pattern, &reconstructed_url) {
                return true;
            }
        }
    }
    false
}

fn is_bare_host_target_with_path(part: &str) -> bool {
    if part.contains("://") {
        return false;
    }

    if part.starts_with('!')
        || part.starts_with('*')
        || part.starts_with('$')
        || part.starts_with('^')
        || (part.starts_with('/') && part.ends_with('/'))
        || (part.starts_with('/') && part.ends_with("/i"))
    {
        return false;
    }

    BARE_HOST_PATH_TARGET_REGEX.is_match(part)
}

/// If `token` is a `<scheme>://...` op whose scheme is neither a known protocol
/// nor a recognised alias — and not a real URL scheme that is legitimately used
/// as a pattern (http/https/ws/wss) — return the offending scheme name. Used to
/// distinguish a mistyped protocol (E002) from a genuinely missing one (E001).
fn unknown_protocol_scheme(token: &str) -> Option<String> {
    let caps = PROTOCOL_REGEX.captures(token)?;
    let scheme = caps.get(1)?.as_str();
    // Real URL schemes are valid patterns (e.g. `http://host/path`), never E002.
    if matches!(scheme, "http" | "https" | "ws" | "wss" | "set") {
        return None;
    }
    if Protocol::parse(scheme).is_some() {
        return None;
    }
    if Protocol::parse(Protocol::resolve_alias(scheme)).is_some() {
        return None;
    }
    Some(scheme.to_string())
}

/// Whether an operator protocol requires a non-empty value. Most ops are
/// meaningless without one (e.g. `reqHeaders://`, `redirect://`, `file://`):
/// an empty value means the op silently does nothing, so we reject it instead
/// of saving an ineffective rule. The allow-empty set mirrors the protocols
/// whose `value_type` is "empty" in `crate::syntax` (pure switches / control
/// directives) plus `referer://`, where an empty value intentionally removes
/// the Referer header (exercised by the e2e referer-remove fixture).
fn protocol_requires_value(protocol: Protocol) -> bool {
    !matches!(
        protocol,
        Protocol::Delete
            | Protocol::Skip
            | Protocol::ReqCors
            | Protocol::ResCors
            | Protocol::Http3
            | Protocol::TlsIntercept
            | Protocol::TlsPassthrough
            | Protocol::Passthrough
            | Protocol::DevTools
            | Protocol::Referer
    )
}

fn extract_pattern_and_protocols(parts: &[String]) -> Result<ParsedPatternResult> {
    if parts.is_empty() {
        return Err(BifrostError::Parse("Empty rule".to_string()));
    }

    let mut patterns = Vec::new();
    let mut protocol_values = Vec::new();
    let mut include_filters = Vec::new();
    let mut exclude_filters = Vec::new();
    let mut line_props = LineProps::default();

    for part in parts.iter() {
        if let Some(stripped) = part.strip_prefix(INCLUDE_FILTER_PREFIX) {
            let filter_value = strip_backticks(stripped);
            if let Some(filter) = parse_filter(&filter_value) {
                include_filters.push(filter);
            }
            continue;
        }

        if let Some(stripped) = part.strip_prefix(EXCLUDE_FILTER_PREFIX) {
            let filter_value = strip_backticks(stripped);
            if let Some(filter) = parse_filter(&filter_value) {
                exclude_filters.push(filter);
            }
            continue;
        }

        if let Some(stripped) = part.strip_prefix(LINE_PROPS_PREFIX) {
            let props_value = strip_backticks(stripped);
            line_props = parse_line_props(&props_value);
            continue;
        }

        if let Some(caps) = PROTOCOL_REGEX.captures(part) {
            let proto_name = caps.get(1).unwrap().as_str();
            let raw_value = caps.get(2).unwrap().as_str();
            let value = strip_backticks(raw_value);

            if let Some(protocol) = Protocol::parse(proto_name) {
                if protocol == Protocol::Proxy {
                    protocol_values.push((protocol, proxy_value(proto_name, value)?));
                    continue;
                }
                if (protocol == Protocol::Http
                    || protocol == Protocol::Https
                    || protocol == Protocol::Ws
                    || protocol == Protocol::Wss
                    || protocol == Protocol::Tunnel)
                    && !is_target_address(&value)
                {
                    let reconstructed_url = format!("{}://{}", proto_name.to_lowercase(), value);
                    let is_same_as_pattern = patterns.iter().any(|p: &String| {
                        let pattern_url = if p.starts_with("http://")
                            || p.starts_with("https://")
                            || p.starts_with("ws://")
                            || p.starts_with("wss://")
                        {
                            p.clone()
                        } else {
                            format!("{}://{}", proto_name.to_lowercase(), p)
                        };
                        urls_match_for_passthrough(&pattern_url, &reconstructed_url)
                    });
                    if is_same_as_pattern {
                        protocol_values.push((Protocol::Passthrough, String::new()));
                    } else if !patterns.is_empty() {
                        protocol_values.push((protocol, value));
                    } else {
                        patterns.push(part.clone());
                    }
                } else if (protocol == Protocol::Http
                    || protocol == Protocol::Https
                    || protocol == Protocol::Ws
                    || protocol == Protocol::Wss
                    || protocol == Protocol::Tunnel)
                    && patterns.is_empty()
                {
                    patterns.push(part.clone());
                } else {
                    protocol_values.push((protocol, value));
                }
            } else {
                let resolved = Protocol::resolve_alias(proto_name);
                if let Some(protocol) = Protocol::parse(resolved) {
                    protocol_values.push((protocol, value));
                } else if proto_name == "filter" {
                    // Legacy Whistle-style `filter://` is a control marker. It
                    // is not represented as a runtime protocol in bifrost, but
                    // existing rule fixtures and saved rules may still carry it
                    // alongside a real operation such as `host://`.
                    continue;
                } else {
                    // Unknown / mistyped scheme. Stay tolerant here: keep it as a
                    // (URL-like) pattern so multi-op rules that still carry a valid
                    // protocol elsewhere on the line continue to parse. If the line
                    // ends up with no valid protocol at all, the caller surfaces it
                    // as E002 "Unknown protocol" instead of a misleading E001.
                    patterns.push(part.clone());
                }
            }
        } else if HOST_PORT_REGEX.is_match(part) {
            if patterns.is_empty() {
                patterns.push(part.clone());
            } else {
                protocol_values.push((Protocol::Host, part.clone()));
            }
        } else {
            let is_passthrough = check_passthrough_without_protocol(part, &patterns);
            if is_passthrough {
                protocol_values.push((Protocol::Passthrough, String::new()));
            } else if !patterns.is_empty()
                && protocol_values.is_empty()
                && (is_bare_host_target_with_path(part)
                    || (looks_like_host_pattern(part)
                        && patterns.iter().any(|p| has_path_like_component(p))))
            {
                protocol_values.push((Protocol::Host, part.clone()));
            } else {
                patterns.push(part.clone());
            }
        }
    }

    if patterns.is_empty() {
        return Err(BifrostError::Parse("No pattern found in rule".to_string()));
    }

    let patterns: Vec<String> = patterns.into_iter().map(|p| strip_backticks(&p)).collect();

    Ok((
        patterns,
        protocol_values,
        include_filters,
        exclude_filters,
        line_props,
    ))
}

fn strip_backticks(s: &str) -> String {
    if s.starts_with('`') && s.ends_with('`') && s.len() >= 2 {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_rule() {
        let rules = parse_line("example.com host://127.0.0.1").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "example.com");
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "127.0.0.1");
    }

    #[test]
    fn test_parse_multi_protocol_rule() {
        let rules = parse_line("example.com host://127.0.0.1 reqHeaders://{test=1}").unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[1].protocol, Protocol::ReqHeaders);
    }

    #[test]
    fn test_parse_comment_line() {
        let rules = parse_line("# this is a comment").unwrap();
        assert!(rules.is_empty());
    }

    #[test]
    fn test_parse_empty_line() {
        let rules = parse_line("").unwrap();
        assert!(rules.is_empty());
    }

    #[test]
    fn test_parse_whitespace_line() {
        let rules = parse_line("   \t  ").unwrap();
        assert!(rules.is_empty());
    }

    #[test]
    fn test_parse_wildcard_pattern() {
        let rules = parse_line("*.example.com host://127.0.0.1").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "*.example.com");
    }

    #[test]
    fn test_parse_regex_pattern() {
        let rules = parse_line("/example\\.com/ host://127.0.0.1").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "/example\\.com/");
    }

    #[test]
    fn test_parse_regex_pattern_case_insensitive() {
        let rules = parse_line("/example\\.com/i host://127.0.0.1").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "/example\\.com/i");
    }

    #[test]
    fn test_parse_rules_multiline() {
        let text = r#"
# Comment line
example.com host://127.0.0.1
*.api.com proxy://proxy.local:8080

192.168.1.1 passthrough://
"#;
        let rules = parse_rules(text).unwrap();
        assert_eq!(rules.len(), 3);
    }

    #[test]
    fn test_parse_rules_continuation() {
        let text = r#"example.com \
host://127.0.0.1 \
reqHeaders://{test=1}"#;
        let rules = parse_rules(text).unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].line, Some(1));
        assert_eq!(rules[1].line, Some(1));
    }

    #[test]
    fn test_parse_with_inline_values() {
        let mut values = HashMap::new();
        values.insert("config.json".to_string(), "value_from_json".to_string());

        let parser = RuleParser::with_values(values);
        let result = parser.parse_line("example.com host://{config.json}");
        assert!(result.is_ok());
    }

    #[test]
    fn test_split_rule_parts() {
        let parts = split_rule_parts("example.com host://127.0.0.1");
        assert_eq!(parts, vec!["example.com", "host://127.0.0.1"]);
    }

    #[test]
    fn test_split_rule_parts_with_regex() {
        let parts = split_rule_parts("/test\\.com/ host://127.0.0.1");
        assert_eq!(parts, vec!["/test\\.com/", "host://127.0.0.1"]);
    }

    #[test]
    fn test_split_rule_parts_with_regex_case_insensitive() {
        let parts = split_rule_parts("/test\\.com/i host://127.0.0.1");
        assert_eq!(parts, vec!["/test\\.com/i", "host://127.0.0.1"]);
    }

    #[test]
    fn test_split_rule_parts_with_regex_escaped_slash() {
        let parts = split_rule_parts(r"/example\.com\/api\/v[0-9]+/ http://localhost:8000/");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], r"/example\.com\/api\/v[0-9]+/");
        assert_eq!(parts[1], "http://localhost:8000/");
    }

    #[test]
    fn test_split_rule_parts_with_regex_multiple_escaped_slashes() {
        let parts = split_rule_parts(r"/a\/b\/c\/d/ host://127.0.0.1");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], r"/a\/b\/c\/d/");
        assert_eq!(parts[1], "host://127.0.0.1");
    }

    #[test]
    fn test_protocol_alias_resolution() {
        let rules = parse_line("example.com hosts://127.0.0.1").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].protocol, Protocol::Host);
    }

    #[test]
    fn test_parse_ip_pattern() {
        let rules = parse_line("192.168.1.1 passthrough://").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "192.168.1.1");
    }

    #[test]
    fn test_parse_cidr_pattern() {
        let rules = parse_line("192.168.0.0/16 proxy://proxy.local:8080").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "192.168.0.0/16");
    }

    #[test]
    fn test_parse_invalid_rule_no_protocol() {
        let result = parse_line("example.com");
        assert!(result.is_err());
    }

    #[test]
    fn test_rule_parser_set_value() {
        let mut parser = RuleParser::new();
        parser.set_value("key".to_string(), "value".to_string());
        assert_eq!(parser.values.get("key"), Some(&"value".to_string()));
    }

    #[test]
    fn test_expand_inline_values() {
        let mut values = HashMap::new();
        values.insert("data.json".to_string(), "expanded_value".to_string());

        let result = expand_inline_values("test {data.json} end", &values);
        assert_eq!(result, "test expanded_value end");
    }

    #[test]
    fn test_expand_inline_values_no_match() {
        let values = HashMap::new();
        let result = expand_inline_values("test {unknown.json} end", &values);
        assert_eq!(result, "test {unknown.json} end");
    }

    #[test]
    fn test_source_aware_key_value_references_survive_inline_expansion() {
        let mut values = HashMap::new();
        values.insert(
            "literal_ampersand".to_string(),
            "session=safe&injected=yes".to_string(),
        );

        for protocol in [
            "reqHeaders",
            "resHeaders",
            "reqCookies",
            "resCookies",
            "trailers",
        ] {
            let rule_text = format!("example.com {protocol}://{{literal_ampersand}}");
            let rules = RuleParser::with_values(values.clone())
                .parse_rules(&rule_text)
                .expect("source-aware rule should parse");

            assert_eq!(rules.len(), 1, "protocol {protocol}");
            assert_eq!(rules[0].value, "{literal_ampersand}", "protocol {protocol}");
            assert_eq!(
                rules[0].value_source,
                crate::rule::ValueSource::ValueRef("literal_ampersand".to_string()),
                "protocol {protocol}"
            );
        }
    }

    #[test]
    fn test_parse_negated_pattern() {
        let rules = parse_line("!*.example.com passthrough://").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(rules[0].is_negated());
    }

    #[test]
    fn test_parse_multiple_protocols() {
        let rules =
            parse_line("example.com host://127.0.0.1 proxy://proxy:8080 reqDelay://1000").unwrap();
        assert_eq!(rules.len(), 3);
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[1].protocol, Protocol::Proxy);
        assert_eq!(rules[2].protocol, Protocol::ReqDelay);
    }

    #[test]
    fn test_parse_rules_with_line_numbers() {
        let text = "line1.com host://1\nline2.com host://2\nline3.com host://3";
        let rules = parse_rules(text).unwrap();
        assert_eq!(rules[0].line, Some(1));
        assert_eq!(rules[1].line, Some(2));
        assert_eq!(rules[2].line, Some(3));
    }

    #[test]
    fn test_rule_parser_default() {
        let parser = RuleParser::default();
        assert!(parser.values.is_empty());
    }

    #[test]
    fn test_expand_inline_values_varname() {
        let mut values = HashMap::new();
        values.insert("myResponse".to_string(), r#"{"ok":true}"#.to_string());

        let result = expand_inline_values("test {myResponse} end", &values);
        assert_eq!(result, r#"test {"ok":true} end"#);
    }

    #[test]
    fn test_expand_inline_values_nested() {
        let mut values = HashMap::new();
        values.insert("inner".to_string(), "resolved_inner".to_string());
        values.insert("outer".to_string(), "prefix_{inner}_suffix".to_string());

        let result = expand_inline_values("{outer}", &values);
        assert_eq!(result, "prefix_resolved_inner_suffix");
    }

    #[test]
    fn test_expand_inline_values_preserve_template_vars() {
        let mut values = HashMap::new();
        values.insert(
            "response".to_string(),
            r#"{"url":"${url}","time":${now}}"#.to_string(),
        );

        let result = expand_inline_values("{response}", &values);
        assert_eq!(result, r#"{"url":"${url}","time":${now}}"#);
    }

    #[test]
    fn test_expand_inline_values_skip_template_syntax() {
        let values = HashMap::new();
        let result = expand_inline_values("${host} and {varName}", &values);
        assert_eq!(result, "${host} and {varName}");
    }

    #[test]
    fn test_expand_inline_values_multiple_same_var() {
        let mut values = HashMap::new();
        values.insert("val".to_string(), "X".to_string());

        let result = expand_inline_values("{val}-{val}-{val}", &values);
        assert_eq!(result, "X-X-X");
    }

    #[test]
    fn test_expand_inline_values_deep_nested() {
        let mut values = HashMap::new();
        values.insert("a".to_string(), "{b}".to_string());
        values.insert("b".to_string(), "{c}".to_string());
        values.insert("c".to_string(), "final".to_string());

        let result = expand_inline_values("{a}", &values);
        assert_eq!(result, "final");
    }

    #[test]
    fn test_parse_with_varname_values() {
        let mut values = HashMap::new();
        values.insert("myHost".to_string(), "127.0.0.1:8080".to_string());

        let parser = RuleParser::with_values(values);
        let rules = parser.parse_line("example.com host://{myHost}").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].value, "127.0.0.1:8080");
    }

    #[test]
    fn test_parse_with_nested_template() {
        let mut values = HashMap::new();
        values.insert(
            "mockBody".to_string(),
            r#"{"host":"${hostname}","path":"${path}"}"#.to_string(),
        );

        let parser = RuleParser::with_values(values);
        let rules = parser
            .parse_line("example.com resBody://{mockBody}")
            .unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].value, r#"{"host":"${hostname}","path":"${path}"}"#);
    }

    #[test]
    fn test_parse_bare_host_port() {
        let rules = parse_line("example.com 127.0.0.1:3000").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "example.com");
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "127.0.0.1:3000");
    }

    #[test]
    fn test_parse_bare_host_port_with_path() {
        let rules = parse_line("example.com 127.0.0.1:3000/api").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "example.com");
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "127.0.0.1:3000/api");
    }

    #[test]
    fn test_parse_bare_host_port_with_deep_path() {
        let rules = parse_line("example.com localhost:8080/api/v1/users").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "example.com");
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "localhost:8080/api/v1/users");
    }

    #[test]
    fn test_parse_bare_host_port_with_other_protocols() {
        let rules = parse_line("example.com 127.0.0.1:3000/api reqHeaders://{x-test=1}").unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "127.0.0.1:3000/api");
        assert_eq!(rules[1].protocol, Protocol::ReqHeaders);
    }

    #[test]
    fn test_parse_bare_domain_with_path_as_host_target() {
        let rules =
            parse_line("gamingpop-boe.bifrost.local/manager gamingpop-boe.bifrost.local/manager")
                .unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "gamingpop-boe.bifrost.local/manager");
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "gamingpop-boe.bifrost.local/manager");
    }

    #[test]
    fn test_parse_bare_domain_as_host_target_when_pattern_exists() {
        let rules = parse_line("www.example.com/api www.example.com").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "www.example.com/api");
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "www.example.com");
    }

    #[test]
    fn test_parse_bare_domain_without_path_still_reports_missing_protocol() {
        let result = parse_rules_tolerant("example.com another.com");
        assert_eq!(result.rules.len(), 0);
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.errors[0].code.as_deref(), Some("E001"));
    }

    #[test]
    fn test_parse_bare_domain_with_path_and_query_as_host_target() {
        let rules = parse_line("example.com/api target.example.com/api/v1?debug=1").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "example.com/api");
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "target.example.com/api/v1?debug=1");
    }

    #[test]
    fn test_parse_protocol_first_multiple_patterns_still_supported() {
        let rules = parse_line("proxy://127.0.0.1:8080 www.example.com api.example.com").unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].pattern, "www.example.com");
        assert_eq!(rules[0].protocol, Protocol::Proxy);
        assert_eq!(rules[1].pattern, "api.example.com");
        assert_eq!(rules[1].protocol, Protocol::Proxy);
    }

    #[test]
    fn test_host_port_regex() {
        assert!(HOST_PORT_REGEX.is_match("127.0.0.1:3000"));
        assert!(HOST_PORT_REGEX.is_match("127.0.0.1:3000/api"));
        assert!(HOST_PORT_REGEX.is_match("localhost:8080"));
        assert!(HOST_PORT_REGEX.is_match("localhost:8080/path/to/api"));
        assert!(HOST_PORT_REGEX.is_match("[::1]:8080"));
        assert!(HOST_PORT_REGEX.is_match("[::1]:8080/api"));
        assert!(!HOST_PORT_REGEX.is_match("example.com"));
        assert!(!HOST_PORT_REGEX.is_match("host://127.0.0.1:3000"));
        assert!(!HOST_PORT_REGEX.is_match("*.example.com"));
        assert!(
            !HOST_PORT_REGEX.is_match("my-server.local:3000"),
            "Domain names with port should be treated as patterns, not host targets"
        );
        assert!(
            !HOST_PORT_REGEX.is_match("portmatch.local:8080"),
            "Domain names with port should be treated as patterns, not host targets"
        );
    }

    #[test]
    fn test_parse_domain_with_port_as_pattern() {
        let rules = parse_line("portmatch.local:8080 http://127.0.0.1:3000").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "portmatch.local:8080");
        assert_eq!(rules[0].protocol, Protocol::Http);
        assert_eq!(rules[0].value, "127.0.0.1:3000");
    }

    #[test]
    fn test_parse_full_url_as_pattern() {
        let rules =
            parse_line("https://full-match.local:443/api/v1 http://127.0.0.1:3000").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "https://full-match.local:443/api/v1");
        assert_eq!(rules[0].protocol, Protocol::Http);
        assert_eq!(rules[0].value, "127.0.0.1:3000");
    }

    #[test]
    fn test_parse_include_filter() {
        let rules = parse_line("example.com host://127.0.0.1 includeFilter://m:GET").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].include_filters.len(), 1);
        assert!(rules[0].exclude_filters.is_empty());
    }

    #[test]
    fn test_parse_exclude_filter() {
        let rules = parse_line("example.com host://127.0.0.1 excludeFilter:///admin/").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(rules[0].include_filters.is_empty());
        assert_eq!(rules[0].exclude_filters.len(), 1);
    }

    #[test]
    fn test_parse_whistle_style_wildcard_exclude_filter() {
        let rules = parse_line("example.com host://127.0.0.1 excludeFilter://*/alice/*").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(rules[0].include_filters.is_empty());
        assert_eq!(rules[0].exclude_filters.len(), 1);
    }

    #[test]
    fn test_parse_whistle_style_wildcard_include_filter() {
        let rules = parse_line("example.com host://127.0.0.1 includeFilter://*/alice/*").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].include_filters.len(), 1);
        assert!(rules[0].exclude_filters.is_empty());
    }

    #[test]
    fn test_parse_multiple_filters() {
        let rules = parse_line(
            "example.com host://127.0.0.1 includeFilter://m:GET includeFilter:///api/ excludeFilter:///admin/",
        )
        .unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].include_filters.len(), 2);
        assert_eq!(rules[0].exclude_filters.len(), 1);
    }

    #[test]
    fn test_parse_line_props_important() {
        let rules = parse_line("example.com host://127.0.0.1 lineProps://important").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(rules[0].line_props.important);
        assert!(!rules[0].line_props.disabled);
    }

    #[test]
    fn test_parse_line_props_disabled() {
        let rules = parse_line("example.com host://127.0.0.1 lineProps://disabled").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(!rules[0].line_props.important);
        assert!(rules[0].line_props.disabled);
    }

    #[test]
    fn test_parse_line_props_multiple() {
        let rules =
            parse_line("example.com host://127.0.0.1 lineProps://important,disabled").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(rules[0].line_props.important);
        assert!(rules[0].line_props.disabled);
    }

    #[test]
    fn test_important_priority() {
        let rules1 = parse_line("example.com host://127.0.0.1").unwrap();
        let rules2 = parse_line("example.com host://127.0.0.1 lineProps://important").unwrap();

        assert!(rules2[0].priority() > rules1[0].priority());
        assert!(rules2[0].priority() >= 10000);
    }

    #[test]
    fn test_parse_filters_with_backticks() {
        let rules =
            parse_line("example.com host://127.0.0.1 includeFilter://`m:GET,POST`").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].include_filters.len(), 1);
    }

    #[test]
    fn test_parse_line_block_basic() {
        let text = r#"line`
host://127.0.0.1
example.com
`"#;
        let rules = parse_rules(text).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "example.com");
        assert_eq!(rules[0].protocol, Protocol::Host);
    }

    #[test]
    fn test_parse_line_block_with_filters() {
        let text = r#"line`
host://127.0.0.1
example.com
includeFilter://m:GET
excludeFilter:///admin/
`"#;
        let rules = parse_rules(text).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "example.com");
        assert_eq!(rules[0].include_filters.len(), 1);
        assert_eq!(rules[0].exclude_filters.len(), 1);
    }

    #[test]
    fn test_parse_line_block_with_line_props() {
        let text = r#"line`
host://127.0.0.1
example.com
lineProps://important
`"#;
        let rules = parse_rules(text).unwrap();
        assert_eq!(rules.len(), 1);
        assert!(rules[0].line_props.important);
    }

    #[test]
    fn test_parse_combined_filters_and_props() {
        let rules = parse_line(
            "example.com host://127.0.0.1 includeFilter://m:GET excludeFilter:///admin/ lineProps://important",
        )
        .unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].include_filters.len(), 1);
        assert_eq!(rules[0].exclude_filters.len(), 1);
        assert!(rules[0].line_props.important);
    }

    #[test]
    fn test_is_disabled() {
        let rules1 = parse_line("example.com host://127.0.0.1").unwrap();
        let rules2 = parse_line("example.com host://127.0.0.1 lineProps://disabled").unwrap();

        assert!(!rules1[0].is_disabled());
        assert!(rules2[0].is_disabled());
    }

    #[test]
    fn test_extract_markdown_value_blocks() {
        let mut values = HashMap::new();
        let text = r#"
# Comment
example.com resBody://{my_response}

``` my_response
{"status":"ok"}
```
"#;
        let result = extract_markdown_value_blocks(text, &mut values);
        assert_eq!(
            values.get("my_response"),
            Some(&r#"{"status":"ok"}"#.to_string())
        );
        assert!(!result.contains("```"));
    }

    #[test]
    fn test_extract_markdown_value_blocks_multiple() {
        let mut values = HashMap::new();
        let text = r#"
example.com resBody://{response1}
another.com resBody://{response2}

``` response1
content1
```

``` response2
content2
```
"#;
        let result = extract_markdown_value_blocks(text, &mut values);
        assert_eq!(values.get("response1"), Some(&"content1".to_string()));
        assert_eq!(values.get("response2"), Some(&"content2".to_string()));
        assert!(!result.contains("```"));
    }

    #[test]
    fn test_extract_markdown_value_blocks_multiline() {
        let mut values = HashMap::new();
        let text = r#"
example.com resBody://{json_data}

``` json_data
{
  "name": "test",
  "value": 123
}
```
"#;
        let result = extract_markdown_value_blocks(text, &mut values);
        let expected = r#"{
  "name": "test",
  "value": 123
}"#;
        assert_eq!(values.get("json_data"), Some(&expected.to_string()));
        assert!(!result.contains("```"));
    }

    #[test]
    fn test_parse_rules_with_markdown_value_blocks() {
        let text = r#"
example.com resBody://{custom_response}

``` custom_response
{"custom":"response"}
```
"#;
        let rules = parse_rules(text).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "example.com");
        assert_eq!(rules[0].value, r#"{"custom":"response"}"#);
    }

    #[test]
    fn test_parse_rules_with_multiple_markdown_blocks() {
        let text = r#"
test1.local resBody://{body1}
test2.local resBody://{body2}

``` body1
first content
```

``` body2
second content
```
"#;
        let rules = parse_rules(text).unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].value, "first content");
        assert_eq!(rules[1].value, "second content");
    }

    #[test]
    fn test_inline_script_blocks_validate_without_missing_file_references() {
        let text = r#"
example.com reqScript://{request_inline} resScript://{response_inline} resStreamScript://{stream_inline}
```request_inline
request.headers["X-Test"] = "1";
```
```response_inline
response.headers["X-Test"] = "1";
```
```stream_inline
stream.mode = "transform";
stream.onEvent = event => ({ data: event.data });
```
"#;
        let result = validate_rules_with_context(text, &HashMap::new());

        assert!(result.valid, "{:?}", result.errors);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert!(result.script_references.is_empty());
        assert_eq!(result.defined_variables.len(), 3);
    }

    #[test]
    fn test_named_response_stream_script_is_reported_for_editor_navigation() {
        let result = validate_rules_with_context(
            "example.com resStreamScript://stream-adapter",
            &HashMap::new(),
        );

        assert!(result.valid, "{:?}", result.errors);
        assert_eq!(result.script_references.len(), 1);
        assert_eq!(result.script_references[0].name, "stream-adapter");
        assert_eq!(result.script_references[0].script_type, "response");
    }

    #[test]
    fn test_parse_reqheaders_markdown_value_with_hash_lines() {
        let text = r#"
https://app.example.test/api/ https://app.example.test/api/
https://app.example.test/api/ reqHeaders://{env_block}
```env_block
X-Test-Env:test_env
#comment_marker
X-Test-Flag:1
## X-Ignored-Env: ignored comment
```

https://app.example.test http://localhost:8000/
wss://app.example.test/ ws://localhost:8000/
"#;

        let parser = RuleParser::new();
        let (rules, values) = parser.parse_rules_with_inline_values(text).unwrap();

        assert_eq!(
            rules.len(),
            4,
            "all rules before and after the value block should remain"
        );
        assert_eq!(rules[0].pattern, "https://app.example.test/api/");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
        assert_eq!(rules[1].pattern, "https://app.example.test/api/");
        assert_eq!(rules[1].protocol, Protocol::ReqHeaders);
        assert_eq!(rules[1].value, "{env_block}");
        assert_eq!(rules[2].pattern, "https://app.example.test");
        assert_eq!(rules[2].protocol, Protocol::Http);
        assert_eq!(rules[2].value, "localhost:8000/");
        assert_eq!(rules[3].pattern, "wss://app.example.test/");
        assert_eq!(rules[3].protocol, Protocol::Ws);
        assert_eq!(rules[3].value, "localhost:8000/");

        let env_block = values
            .get("env_block")
            .expect("env_block inline value should be extracted");
        assert!(env_block.contains("#comment_marker"));
        assert!(env_block.contains("## X-Ignored-Env: ignored comment"));
    }

    #[test]
    fn test_extract_markdown_blocks_overwrite_existing() {
        let mut values = HashMap::new();
        values.insert("existing".to_string(), "original".to_string());

        let text = r#"
``` existing
new_value
```
"#;
        extract_markdown_value_blocks(text, &mut values);
        assert_eq!(values.get("existing"), Some(&"new_value".to_string()));
    }

    #[test]
    fn test_parse_paren_content_with_space() {
        let rules = parse_line("example.com reqHeaders://(X-Custom: value)").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].protocol, Protocol::ReqHeaders);
        assert_eq!(rules[0].value, "(X-Custom: value)");
    }

    #[test]
    fn test_parse_multiple_protocols_with_paren_content() {
        let rules =
            parse_line("*.api.test tlsIntercept:// reqHeaders://(X-Intercepted: true)").unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].protocol, Protocol::TlsIntercept);
        assert_eq!(rules[1].protocol, Protocol::ReqHeaders);
        assert_eq!(rules[1].value, "(X-Intercepted: true)");
    }

    #[test]
    fn test_split_rule_parts_preserves_paren_content() {
        let parts = split_rule_parts("example.com reqHeaders://(X-Header: with space)");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], "example.com");
        assert_eq!(parts[1], "reqHeaders://(X-Header: with space)");
    }

    #[test]
    fn test_split_rule_parts_multiple_protocols_with_paren() {
        let parts = split_rule_parts("*.test tlsIntercept:// reqHeaders://(Auth: Bearer token)");
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], "*.test");
        assert_eq!(parts[1], "tlsIntercept://");
        assert_eq!(parts[2], "reqHeaders://(Auth: Bearer token)");
    }

    #[test]
    fn test_split_rule_parts_protocol_then_pattern() {
        let parts = split_rule_parts("host://127.0.0.1 example.com");
        assert_eq!(parts, vec!["host://127.0.0.1", "example.com"]);
    }

    #[test]
    fn test_split_rule_parts_protocol_then_multiple_patterns() {
        let parts = split_rule_parts("proxy://127.0.0.1:8080 www.example.com api.example.com");
        assert_eq!(
            parts,
            vec![
                "proxy://127.0.0.1:8080",
                "www.example.com",
                "api.example.com"
            ]
        );
    }

    #[test]
    fn test_parse_passthrough_same_url() {
        let rules = parse_line("https://example.com/api/ https://example.com/api/").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "https://example.com/api/");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
        assert_eq!(rules[0].value, "");
    }

    #[test]
    fn test_parse_passthrough_same_url_without_trailing_slash() {
        let rules = parse_line("https://example.com/api https://example.com/api").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "https://example.com/api");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
        assert_eq!(rules[0].value, "");
    }

    #[test]
    fn test_parse_passthrough_with_mismatched_trailing_slash() {
        let rules = parse_line("https://example.com/api/ https://example.com/api").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "https://example.com/api/");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
        assert_eq!(rules[0].value, "");
    }

    #[test]
    fn test_parse_passthrough_in_multi_rule_file() {
        let content = r#"
# Sample
https://example.com/api/ https://example.com/api/
https://example.com http://localhost:8000/
wss://example.com/ ws://localhost:8000/
"#;
        let rules = parse_rules(content).unwrap();
        assert_eq!(rules.len(), 3);
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
        assert_eq!(rules[1].protocol, Protocol::Http);
        assert_eq!(rules[2].protocol, Protocol::Ws);
    }

    #[test]
    fn test_parse_different_url_not_passthrough() {
        let rules = parse_line("https://example.com/api/ http://localhost:8000/").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].protocol, Protocol::Http);
        assert_ne!(rules[0].protocol, Protocol::Passthrough);
    }

    #[test]
    fn test_parse_passthrough_without_protocol_prefix() {
        let rules = parse_line("https://example.com/api/ example.com/api/").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "https://example.com/api/");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
        assert_eq!(rules[0].value, "");
    }

    #[test]
    fn test_parse_passthrough_without_protocol_prefix_no_trailing_slash() {
        let rules = parse_line("https://example.com/api example.com/api").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "https://example.com/api");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
    }

    #[test]
    fn test_parse_passthrough_without_protocol_domain_only() {
        let rules = parse_line("https://example.com example.com").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "https://example.com");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
    }

    #[test]
    fn test_parse_passthrough_ws_without_protocol() {
        let rules = parse_line("wss://example.com/ws example.com/ws").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "wss://example.com/ws");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
    }

    #[test]
    fn test_parse_not_passthrough_different_path() {
        let rules = parse_line("https://example.com/api/ example.com/other/").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "https://example.com/api/");
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "example.com/other/");
    }

    #[test]
    fn test_parse_passthrough_with_valid_redirect() {
        let rules =
            parse_line("https://example.com/api/ example.com/api/ http://localhost:8000/").unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
        assert_eq!(rules[1].protocol, Protocol::Http);
    }

    #[test]
    fn test_parse_rules_tolerant_with_errors() {
        let content = r#"
# Valid rules
example.com http://localhost:8000/
test.local host://127.0.0.1:3000

# Invalid rule - no protocol
invalid.com another.com

# Another valid rule
valid.com http://localhost:9000/
"#;
        let result = parse_rules_tolerant(content);
        assert_eq!(result.rules.len(), 3);
        assert_eq!(result.errors.len(), 1);

        let error = &result.errors[0];
        assert!(error.message.contains("No protocol"));
        assert_eq!(error.line, 7);
        assert!(error.start_column > 0);
        assert!(error.end_column > error.start_column);
        assert!(error.suggestion.is_some());
        assert!(error.code.is_some());
        assert_eq!(error.code.as_ref().unwrap(), "E001");
    }

    #[test]
    fn test_parse_rules_tolerant_all_valid() {
        let content = r#"
example.com http://localhost:8000/
test.local host://127.0.0.1:3000
"#;
        let result = parse_rules_tolerant(content);
        assert_eq!(result.rules.len(), 2);
        assert!(result.errors.is_empty());
    }

    #[test]
    fn test_parse_rules_tolerant_with_passthrough() {
        let content = r#"
# Passthrough rule
https://example.com/api/ https://example.com/api/
# Redirect rule
https://example.com http://localhost:8000/
"#;
        let result = parse_rules_tolerant(content);
        assert_eq!(result.rules.len(), 2);
        assert!(result.errors.is_empty());
        assert_eq!(result.rules[0].protocol, Protocol::Passthrough);
        assert_eq!(result.rules[1].protocol, Protocol::Http);
    }

    #[test]
    fn test_validate_rules_returns_errors() {
        let content = r#"
valid.com http://localhost:8000/
invalid.com another.com
"#;
        let errors = validate_rules(content);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].line, 3);
    }

    #[test]
    fn test_validate_rules_no_errors() {
        let content = r#"
valid.com http://localhost:8000/
test.local host://127.0.0.1:3000
"#;
        let errors = validate_rules(content);
        assert!(errors.is_empty());
    }

    #[test]
    fn test_parse_error_detailed_info() {
        let content = "  invalid.com another.com";
        let result = parse_rules_tolerant(content);
        assert_eq!(result.errors.len(), 1);

        let error = &result.errors[0];
        assert_eq!(error.line, 1);
        assert!(error.start_column > 2);
        assert!(error.suggestion.is_some());
        let suggestion = error.suggestion.as_ref().unwrap();
        assert!(suggestion.contains("http://") || suggestion.contains("passthrough://"));
    }

    #[test]
    fn test_parse_error_severity() {
        let content = "invalid.com another.com";
        let result = parse_rules_tolerant(content);
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.errors[0].severity, ParseErrorSeverity::Error);
    }

    #[test]
    fn test_parse_error_code() {
        let content = "example.com unknownproto://value";
        let result = parse_rules_tolerant(content);
        if !result.errors.is_empty() {
            let error = &result.errors[0];
            assert!(error.code.is_some());
        }
    }

    #[test]
    fn test_valid_rules_file() {
        let content = include_str!("../valid_rules.bifrost");

        println!("\n========== 验证有效规则文件 ==========");
        println!("文件内容行数: {}", content.lines().count());

        let result = parse_rules_tolerant(content);

        println!("\n--- 解析结果 ---");
        println!("成功解析规则数: {}", result.rules.len());
        println!("错误数量: {}", result.errors.len());

        if !result.errors.is_empty() {
            println!("\n--- 错误详情 ---");
            for error in &result.errors {
                println!(
                    "  Line {}, Col {}-{} [{}] ({}): {}",
                    error.line,
                    error.start_column,
                    error.end_column,
                    format!("{:?}", error.severity).to_lowercase(),
                    error.code.as_deref().unwrap_or("N/A"),
                    error.message
                );
                if let Some(ref suggestion) = error.suggestion {
                    println!("    建议: {}", suggestion);
                }
            }
        }

        println!("\n--- 已解析的规则协议统计 ---");
        let mut protocol_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for rule in &result.rules {
            *protocol_counts
                .entry(rule.protocol.to_str().to_string())
                .or_insert(0) += 1;
        }
        let mut sorted: Vec<_> = protocol_counts.iter().collect();
        sorted.sort_by(|a, b| b.1.cmp(a.1));
        for (protocol, count) in sorted {
            println!("  {}: {}", protocol, count);
        }

        assert!(
            result.errors.is_empty(),
            "有效规则文件不应该有解析错误，但发现 {} 个错误",
            result.errors.len()
        );
        assert!(
            result.rules.len() > 50,
            "有效规则文件应该包含大量规则，但只解析到 {} 条",
            result.rules.len()
        );

        println!("\n✓ 有效规则文件验证通过！共 {} 条规则", result.rules.len());
    }

    #[test]
    fn test_invalid_rules_file() {
        let content = include_str!("../invalid_rules.bifrost");

        println!("\n========== 验证无效规则文件 ==========");
        println!("文件内容行数: {}", content.lines().count());

        let result = parse_rules_tolerant(content);

        println!("\n--- 解析结果 ---");
        println!("成功解析规则数: {}", result.rules.len());
        println!("错误数量: {}", result.errors.len());

        println!("\n--- 错误详情 (Monaco 编辑器格式) ---");
        for error in &result.errors {
            println!(
                "  Line {}, Col {}-{} [{}] ({}): {}",
                error.line,
                error.start_column,
                error.end_column,
                format!("{:?}", error.severity).to_lowercase(),
                error.code.as_deref().unwrap_or("N/A"),
                error.message
            );
            if let Some(ref suggestion) = error.suggestion {
                println!("    建议: {}", suggestion);
            }
            println!();
        }

        println!("--- 容错解析验证 ---");
        println!("在错误规则之间成功解析的有效规则:");
        for rule in &result.rules {
            println!(
                "  ✓ {} -> {}://{}",
                rule.pattern,
                rule.protocol.to_str(),
                rule.value
            );
        }

        assert!(!result.errors.is_empty(), "无效规则文件应该包含解析错误");
        assert!(
            result.rules.len() >= 7,
            "容错解析应该成功解析有效规则，但只解析到 {} 条",
            result.rules.len()
        );

        println!(
            "\n✓ 无效规则文件验证通过！检测到 {} 个错误，容错解析了 {} 条有效规则",
            result.errors.len(),
            result.rules.len()
        );
    }

    #[test]
    fn test_validate_unclosed_code_block() {
        let content = r#"
valid.com http://localhost:8000/

``` jsonResponse
{"code": 0}
"#;
        let result = validate_rules_with_context(content, &HashMap::new());

        println!("\n=== 测试未闭合代码块检测 ===");
        println!("错误数量: {}", result.errors.len());
        for error in &result.errors {
            println!(
                "  Line {}: [{}] {}",
                error.line,
                error.code.as_deref().unwrap_or("N/A"),
                error.message
            );
        }

        assert!(!result.valid, "未闭合代码块应该被检测为无效");
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.code == Some("E005".to_string())),
            "应该有 E005 未闭合代码块错误"
        );
    }

    #[test]
    fn test_validate_undefined_variable() {
        let content = r#"
valid.com http://localhost:8000/
ref.test resBody://{undefinedVar}
"#;
        let result = validate_rules_with_context(content, &HashMap::new());

        println!("\n=== 测试未定义变量检测 ===");
        println!("警告数量: {}", result.warnings.len());
        for warning in &result.warnings {
            println!(
                "  Line {}, Col {}-{}: [{}] {}",
                warning.line,
                warning.start_column,
                warning.end_column,
                warning.code.as_deref().unwrap_or("N/A"),
                warning.message
            );
            if let Some(ref suggestion) = warning.suggestion {
                println!("    建议: {}", suggestion);
            }
        }

        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.code == Some("W001".to_string())),
            "应该有 W001 未定义变量警告"
        );
    }

    #[test]
    fn test_validate_defined_variable() {
        let content = r#"
ref.test resBody://{myResponse}

``` myResponse
{"code": 0, "data": null}
```
"#;
        let result = validate_rules_with_context(content, &HashMap::new());

        println!("\n=== 测试已定义变量 ===");
        println!("规则数量: {}", result.rule_count);
        println!("错误数量: {}", result.errors.len());
        println!("警告数量: {}", result.warnings.len());
        println!("定义的变量: {:?}", result.defined_variables);

        assert!(result.valid, "使用已定义变量应该是有效的");
        assert!(
            result
                .defined_variables
                .iter()
                .any(|v| v.name == "myResponse"),
            "应该检测到 myResponse 变量定义"
        );
    }

    #[test]
    fn test_validate_with_global_values() {
        let content = r#"
ref.test resBody://{globalVar}
"#;
        let mut global_values = HashMap::new();
        global_values.insert("globalVar".to_string(), "global content".to_string());

        let result = validate_rules_with_context(content, &global_values);

        println!("\n=== 测试全局变量引用 ===");
        println!("规则数量: {}", result.rule_count);
        println!("警告数量: {}", result.warnings.len());
        println!("定义的变量: {:?}", result.defined_variables);

        let global_var = result
            .defined_variables
            .iter()
            .find(|v| v.name == "globalVar");
        assert!(global_var.is_some(), "应该包含全局变量");
        assert_eq!(
            global_var.unwrap().source,
            "global",
            "变量来源应该是 global"
        );
    }

    #[test]
    fn test_validate_skip_template_variables() {
        let content = "tpl.test resHeaders://`(X-Time: ${now})`\n";
        let result = validate_rules_with_context(content, &HashMap::new());

        println!("\n=== 测试模板变量不被误报 ===");
        println!("警告数量: {}", result.warnings.len());

        assert!(
            !result.warnings.iter().any(|w| w.message.contains("now")),
            "模板变量 ${{now}} 不应该被当作未定义变量"
        );
    }

    #[test]
    fn test_validate_parentheses_with_spaces() {
        let content = r#"
space.test resBody://(hello world)
space2.test resHeaders://(X-Key: value with spaces)
"#;
        let result = validate_rules_with_context(content, &HashMap::new());

        println!("\n=== 测试小括号内空格检测 ===");
        println!("警告数量: {}", result.warnings.len());
        for warning in &result.warnings {
            println!(
                "  Line {}: [{}] {}",
                warning.line,
                warning.code.as_deref().unwrap_or("N/A"),
                warning.message
            );
            if let Some(ref suggestion) = warning.suggestion {
                println!("    建议: {}", suggestion);
            }
        }

        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.code == Some("W002".to_string())),
            "应该有 W002 小括号内空格警告"
        );
    }

    #[test]
    fn test_validate_parentheses_without_spaces() {
        let content = r#"
valid.test resBody://({"code":0})
valid2.test resHeaders://(X-Key:value)
"#;
        let result = validate_rules_with_context(content, &HashMap::new());

        println!("\n=== 测试无空格的小括号内容 ===");
        println!("警告数量: {}", result.warnings.len());

        assert!(
            !result
                .warnings
                .iter()
                .any(|w| w.code == Some("W002".to_string())),
            "无空格的小括号内容不应该有 W002 警告"
        );
    }

    #[test]
    fn test_validate_script_references() {
        let content = r#"
api.test reqScript://myRequestHandler
api2.test resScript://myResponseHandler
combined.test reqScript://reqHandler resScript://resHandler
"#;
        let result = validate_rules_with_context(content, &HashMap::new());

        println!("\n=== 测试脚本引用提取 ===");
        println!("规则数量: {}", result.rule_count);
        println!("脚本引用数量: {}", result.script_references.len());
        for script_ref in &result.script_references {
            println!(
                "  Line {}: {} script '{}'",
                script_ref.line, script_ref.script_type, script_ref.name
            );
        }

        assert_eq!(result.script_references.len(), 4, "应该检测到 4 个脚本引用");

        let req_scripts: Vec<_> = result
            .script_references
            .iter()
            .filter(|s| s.script_type == "request")
            .collect();
        let res_scripts: Vec<_> = result
            .script_references
            .iter()
            .filter(|s| s.script_type == "response")
            .collect();

        assert_eq!(req_scripts.len(), 2, "应该有 2 个请求脚本引用");
        assert_eq!(res_scripts.len(), 2, "应该有 2 个响应脚本引用");
    }

    #[test]
    fn test_parse_wss_to_wss_forward() {
        let rules = parse_line("wss://a.com wss://echo.websocket.org").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "wss://a.com");
        assert_eq!(rules[0].protocol, Protocol::Wss);
        assert_eq!(rules[0].value, "echo.websocket.org");
    }

    #[test]
    fn test_parse_ws_to_ws_forward() {
        let rules = parse_line("ws://a.com ws://echo.websocket.org").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "ws://a.com");
        assert_eq!(rules[0].protocol, Protocol::Ws);
        assert_eq!(rules[0].value, "echo.websocket.org");
    }

    #[test]
    fn test_parse_wss_to_different_wss_with_path() {
        let rules = parse_line("wss://a.com/path wss://b.com/other").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "wss://a.com/path");
        assert_eq!(rules[0].protocol, Protocol::Wss);
        assert_eq!(rules[0].value, "b.com/other");
    }

    #[test]
    fn test_parse_http_to_http_forward() {
        let rules = parse_line("http://a.com http://b.com").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "http://a.com");
        assert_eq!(rules[0].protocol, Protocol::Http);
        assert_eq!(rules[0].value, "b.com");
    }

    #[test]
    fn test_parse_https_to_https_forward() {
        let rules = parse_line("https://a.com https://b.com").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "https://a.com");
        assert_eq!(rules[0].protocol, Protocol::Https);
        assert_eq!(rules[0].value, "b.com");
    }

    #[test]
    fn test_parse_single_http_localhost_url_as_pattern() {
        let rules = parse_line("http://127.0.0.1:8889").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "http://127.0.0.1:8889");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
    }

    #[test]
    fn test_parse_single_http_ip_url_as_pattern() {
        let rules = parse_line("http://192.168.1.1:3000").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "http://192.168.1.1:3000");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
    }

    #[test]
    fn test_parse_single_https_localhost_url_as_pattern() {
        let rules = parse_line("https://127.0.0.1:443").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "https://127.0.0.1:443");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
    }

    #[test]
    fn test_parse_single_http_localhost_name_as_pattern() {
        let rules = parse_line("http://localhost:8080").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "http://localhost:8080");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
    }

    #[test]
    fn test_parse_single_bare_ip_port_as_pattern() {
        let rules = parse_line("127.0.0.1:8889").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "127.0.0.1:8889");
        assert_eq!(rules[0].protocol, Protocol::Passthrough);
    }

    #[test]
    fn test_parse_single_http_ip_url_with_target() {
        let rules = parse_line("http://127.0.0.1:8889 http://127.0.0.1:9999").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "http://127.0.0.1:8889");
        assert_eq!(rules[0].protocol, Protocol::Http);
        assert_eq!(rules[0].value, "127.0.0.1:9999");
    }

    #[test]
    fn test_parse_http_ip_url_forward_to_localhost() {
        let rules = parse_line("http://192.168.1.100:8080 http://localhost:3000").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "http://192.168.1.100:8080");
        assert_eq!(rules[0].protocol, Protocol::Http);
        assert_eq!(rules[0].value, "localhost:3000");
    }

    #[test]
    fn test_parse_bare_ip_port_forward_to_target() {
        let rules = parse_line("127.0.0.1:8889 http://127.0.0.1:9999").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "127.0.0.1:8889");
        assert_eq!(rules[0].protocol, Protocol::Http);
        assert_eq!(rules[0].value, "127.0.0.1:9999");
    }

    #[test]
    fn test_parse_bare_ip_port_forward_to_host() {
        let rules = parse_line("127.0.0.1:8889 host://127.0.0.1:9999").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "127.0.0.1:8889");
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "127.0.0.1:9999");
        assert_eq!(rules[0].include_filters.len(), 0);
        assert_eq!(rules[0].exclude_filters.len(), 0);
    }

    #[test]
    fn test_parse_https_ip_url_forward() {
        let rules = parse_line("https://10.0.0.1:443 https://10.0.0.2:8443").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "https://10.0.0.1:443");
        assert_eq!(rules[0].protocol, Protocol::Https);
        assert_eq!(rules[0].value, "10.0.0.2:8443");
        assert_eq!(rules[0].include_filters.len(), 0);
        assert_eq!(rules[0].exclude_filters.len(), 0);
    }

    #[test]
    fn test_parse_http_localhost_forward_to_host_protocol() {
        let rules = parse_line("http://localhost:8080 host://192.168.1.1:3000").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "http://localhost:8080");
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "192.168.1.1:3000");
    }

    #[test]
    fn test_validate_single_http_ip_url_no_errors() {
        let content = r#"
http://127.0.0.1:8889
http://127.0.0.1:99900
http://192.168.1.1:3000
https://127.0.0.1:443
http://localhost:8080
127.0.0.1:8889
"#;
        let errors = validate_rules(content);
        assert!(
            errors.is_empty(),
            "Expected no errors for single URL rules, got: {:?}",
            errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_validate_ip_url_forward_rules_no_errors() {
        let content = r#"
http://127.0.0.1:8889 http://127.0.0.1:9999
http://192.168.1.100:8080 http://localhost:3000
127.0.0.1:8889 http://127.0.0.1:9999
127.0.0.1:8889 host://127.0.0.1:9999
https://10.0.0.1:443 https://10.0.0.2:8443
http://localhost:8080 host://192.168.1.1:3000
"#;
        let errors = validate_rules(content);
        assert!(
            errors.is_empty(),
            "Expected no errors for IP URL forward rules, got: {:?}",
            errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_parse_complex_multiline_with_line_blocks_and_markdown_values() {
        let text = r#"
line`
https://m.bifrost.local   http://localhost:5173
includeFilter://m.bifrost.local
excludeFilter://m.bifrost.local/api
excludeFilter://m.bifrost.local/global_config
excludeFilter://m.bifrost.local/devops
excludeFilter://m.bifrost.local/upload
excludeFilter://m.bifrost.local/proxy
excludeFilter://m.bifrost.local/mira/api
excludeFilter://m.bifrost.local/mira/scheduler
`

line`
https://m.bifrost.local2   http://localhost:5173
includeFilter://m.bifrost.local2
excludeFilter://m.bifrost.local2/api
excludeFilter://m.bifrost.local2/global_config
excludeFilter://m.bifrost.local2/devops
excludeFilter://m.bifrost.local2/upload
excludeFilter://m.bifrost.local2/proxy
excludeFilter://m.bifrost.local2/mira/api
excludeFilter://m.bifrost.local2/mira/scheduler
`

```mcp-ppe
x-use-ppe: 1
x-tt-env: ppe_mira_mcp_app
```

```task-ppe
x-use-ppe: 1
x-tt-env: ppe_yqq_test
```

# m.bifrost.local2 reqHeaders://{mcp-ppe}
# m.bifrost.local reqHeaders://{mcp-ppe}
"#;
        let rules = parse_rules(text).unwrap();

        assert_eq!(
            rules.len(),
            2,
            "should have 2 rules (2 line blocks, 2 commented)"
        );

        let rule0 = &rules[0];
        assert_eq!(rule0.pattern, "https://m.bifrost.local");
        assert_eq!(rule0.protocol, Protocol::Http);
        assert_eq!(rule0.value, "localhost:5173");
        assert_eq!(
            rule0.include_filters.len(),
            1,
            "domain-style includeFilter (m.bifrost.local) should be recognized as URL filter"
        );
        assert_eq!(
            rule0.exclude_filters.len(),
            7,
            "domain-style excludeFilter paths should be recognized as URL filters"
        );

        let rule1 = &rules[1];
        assert_eq!(rule1.pattern, "https://m.bifrost.local2");
        assert_eq!(rule1.protocol, Protocol::Http);
        assert_eq!(rule1.value, "localhost:5173");
    }

    #[test]
    fn test_parse_multiline_line_blocks_with_reqheaders_markdown_values() {
        let text = r#"
line`
https://m.bifrost.local   http://localhost:5173
includeFilter://m.bifrost.local
excludeFilter://m.bifrost.local/api
excludeFilter://m.bifrost.local/global_config
excludeFilter://m.bifrost.local/devops
excludeFilter://m.bifrost.local/upload
excludeFilter://m.bifrost.local/proxy
excludeFilter://m.bifrost.local/mira/api
excludeFilter://m.bifrost.local/mira/scheduler
`

line`
https://m.bifrost.local2   http://localhost:5173
includeFilter://m.bifrost.local2
excludeFilter://m.bifrost.local2/api
excludeFilter://m.bifrost.local2/global_config
excludeFilter://m.bifrost.local2/devops
excludeFilter://m.bifrost.local2/upload
excludeFilter://m.bifrost.local2/proxy
excludeFilter://m.bifrost.local2/mira/api
excludeFilter://m.bifrost.local2/mira/scheduler
`

```mcp-ppe
x-use-ppe: 1
x-tt-env: ppe_mira_mcp_app
```

```task-ppe
x-use-ppe: 1
x-tt-env: ppe_yqq_test
```

m.bifrost.local2 reqHeaders://{mcp-ppe}
m.bifrost.local reqHeaders://{mcp-ppe}
"#;
        let rules = parse_rules(text).unwrap();

        assert_eq!(
            rules.len(),
            4,
            "should have 4 rules (2 line blocks + 2 reqHeaders)"
        );

        let rule0 = &rules[0];
        assert_eq!(rule0.pattern, "https://m.bifrost.local");
        assert_eq!(rule0.protocol, Protocol::Http);
        assert_eq!(rule0.value, "localhost:5173");
        assert_eq!(rule0.line, Some(2));

        let rule1 = &rules[1];
        assert_eq!(rule1.pattern, "https://m.bifrost.local2");
        assert_eq!(rule1.protocol, Protocol::Http);
        assert_eq!(rule1.value, "localhost:5173");
        assert_eq!(rule1.line, Some(14));

        let rule2 = &rules[2];
        assert_eq!(rule2.pattern, "m.bifrost.local2");
        assert_eq!(rule2.protocol, Protocol::ReqHeaders);
        assert_eq!(
            rule2.value, "{mcp-ppe}",
            "multi-line markdown value is not expanded inline"
        );

        let rule3 = &rules[3];
        assert_eq!(rule3.pattern, "m.bifrost.local");
        assert_eq!(rule3.protocol, Protocol::ReqHeaders);
        assert_eq!(
            rule3.value, "{mcp-ppe}",
            "multi-line markdown value is not expanded inline"
        );
    }

    #[test]
    fn test_validate_line_block_no_errors() {
        let content = r#"
line`
host://127.0.0.1
example.com
`
"#;
        let result = validate_rules_with_context(content, &HashMap::new());
        assert!(
            result.errors.is_empty(),
            "line block should not produce errors, got: {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
        assert_eq!(result.rule_count, 1);
    }

    #[test]
    fn test_validate_line_block_with_filters_no_errors() {
        let content = r#"
line`
host://127.0.0.1
example.com
includeFilter://m:GET
excludeFilter:///admin/
`
"#;
        let result = validate_rules_with_context(content, &HashMap::new());
        assert!(
            result.errors.is_empty(),
            "line block with filters should not produce errors, got: {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
        assert_eq!(result.rule_count, 1);
    }

    #[test]
    fn test_validate_complex_multiline_with_line_blocks_and_markdown() {
        let content = r#"
line`
`https://m.bifrost.local`   http://localhost:5173
includeFilter://m.bifrost.local
excludeFilter://m.bifrost.local/api
excludeFilter://m.bifrost.local/global_config
excludeFilter://m.bifrost.local/devops
excludeFilter://m.bifrost.local/upload
excludeFilter://m.bifrost.local/proxy
excludeFilter://m.bifrost.local/mira/api
excludeFilter://m.bifrost.local/mira/scheduler
`

line`
`https://m.bifrost.local2`   http://localhost:5173
includeFilter://m.bifrost.local2
excludeFilter://m.bifrost.local2/api
excludeFilter://m.bifrost.local2/global_config
excludeFilter://m.bifrost.local2/devops
excludeFilter://m.bifrost.local2/upload
excludeFilter://m.bifrost.local2/proxy
excludeFilter://m.bifrost.local2/mira/api
excludeFilter://m.bifrost.local2/mira/scheduler
`

```mcp-ppe
x-use-ppe: 1
x-tt-env: ppe_mira_mcp_app
```

```task-ppe
x-use-ppe: 1
x-tt-env: ppe_yqq_test
```

# m.bifrost.local2 reqHeaders://{mcp-ppe}
# m.bifrost.local reqHeaders://{mcp-ppe}
"#;
        let result = validate_rules_with_context(content, &HashMap::new());
        assert!(
            result.errors.is_empty(),
            "complex multiline should not produce errors, got: {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
        assert_eq!(result.rule_count, 2, "2 line blocks, comments excluded");
        assert!(result.valid);
    }

    #[test]
    fn test_validate_line_blocks_with_active_reqheaders() {
        let content = r#"
line`
`https://m.bifrost.local`   http://localhost:5173
includeFilter://m.bifrost.local
excludeFilter://m.bifrost.local/api
`

```mcp-ppe
x-use-ppe: 1
x-tt-env: ppe_mira_mcp_app
```

m.bifrost.local reqHeaders://{mcp-ppe}
"#;
        let result = validate_rules_with_context(content, &HashMap::new());
        assert!(
            result.errors.is_empty(),
            "line block + reqHeaders should not produce errors, got: {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
        assert_eq!(result.rule_count, 2, "1 line block + 1 reqHeaders");

        assert!(
            result.defined_variables.iter().any(|v| v.name == "mcp-ppe"),
            "should detect mcp-ppe variable"
        );
    }

    #[test]
    fn test_validate_line_block_mixed_with_normal_rules() {
        let content = r#"
example.com host://127.0.0.1

line`
`https://test.local`   http://localhost:3000
excludeFilter:///api/
`

another.com proxy://proxy.local:8080
"#;
        let result = validate_rules_with_context(content, &HashMap::new());
        assert!(
            result.errors.is_empty(),
            "mixed rules should not produce errors, got: {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
        assert_eq!(result.rule_count, 3, "2 normal + 1 line block");
    }

    #[test]
    fn test_validate_continuation_lines_no_errors() {
        let content = r#"example.com \
host://127.0.0.1 \
reqHeaders://{test=1}"#;
        let result = validate_rules_with_context(content, &HashMap::new());
        assert!(
            result.errors.is_empty(),
            "continuation lines should not produce errors, got: {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
        assert_eq!(result.rule_count, 2, "host + reqHeaders");
    }

    #[test]
    fn test_validate_unclosed_line_block() {
        let content = r#"
line`
host://127.0.0.1
example.com
"#;
        let result = validate_rules_with_context(content, &HashMap::new());
        assert!(!result.valid);
        assert_eq!(result.errors.len(), 1);
        assert!(result.errors[0].message.contains("Unclosed line block"));
        assert_eq!(result.errors[0].code.as_deref(), Some("E006"));
    }

    #[test]
    fn test_extract_inline_variables_basic() {
        let text = r#"
example.com reqHeaders://{data}

``` data
x-tt-env: boe_xxx
x-tt-env-fe: boe_yyy
```
"#;
        let vars = extract_inline_variables(text);
        assert_eq!(vars.len(), 1);
        assert!(vars.contains_key("data"));
        assert!(vars["data"].contains("x-tt-env"));
    }

    #[test]
    fn test_extract_inline_variables_multiple_blocks() {
        let text = r#"
example.com reqHeaders://{headers}
example.com resBody://{body}

``` headers
x-custom: value
```

``` body
{"status":"ok"}
```
"#;
        let vars = extract_inline_variables(text);
        assert_eq!(vars.len(), 2);
        assert!(vars.contains_key("headers"));
        assert!(vars.contains_key("body"));
    }

    #[test]
    fn test_extract_inline_variables_no_blocks() {
        let text = "example.com host://127.0.0.1";
        let vars = extract_inline_variables(text);
        assert!(vars.is_empty());
    }

    #[test]
    fn test_protocol_relative_scheme_prefix_not_split_as_regex() {
        // `//host` is the protocol-relative ("match all protocols") prefix and must
        // stay a single pattern token rather than being split into `//` + `host`.
        let parts = split_rule_parts("//*.example.com host://127.0.0.1:3000");
        assert_eq!(
            parts[0], "//*.example.com",
            "leading // must not be split off"
        );

        let rules = parse_rules("//*.example.com host://127.0.0.1:3000").unwrap();
        assert_eq!(
            rules.len(),
            1,
            "one rule, not split into a `//` catch-all + wildcard"
        );
        assert_eq!(rules[0].pattern, "//*.example.com");
        // single-level subdomain matches, unrelated host must NOT (no catch-all)
        assert!(
            rules[0]
                .matcher
                .matches("http://www.example.com/", "www.example.com", "/")
                .matched
        );
        assert!(
            !rules[0]
                .matcher
                .matches("http://unrelated.invalid/", "unrelated.invalid", "/")
                .matched
        );

        // bare `//domain` also stays one token
        let parts2 = split_rule_parts("//example.com host://127.0.0.1:3000");
        assert_eq!(parts2[0], "//example.com");

        // a genuine /regex/ token is still tokenized as regex
        let parts3 = split_rule_parts("/foo/ host://127.0.0.1:3000");
        assert_eq!(parts3[0], "/foo/");
    }

    // ---- value validator coverage (status/cache/delay/speed/method/ip/host_port) ----

    fn first_error_with_code<'a>(errors: &'a [ParseError], code: &str) -> Option<&'a ParseError> {
        errors.iter().find(|e| e.code.as_deref() == Some(code))
    }

    #[test]
    fn test_validate_status_code_valid() {
        let errors = validate_rules("api.test statusCode://200");
        assert!(errors.is_empty(), "200 should be accepted: {:?}", errors);
        assert!(validate_rules("api.test statusCode://100").is_empty());
        assert!(validate_rules("api.test statusCode://599").is_empty());
    }

    #[test]
    fn test_validate_status_code_out_of_range() {
        let low = validate_rules("api.test statusCode://99");
        assert!(
            first_error_with_code(&low, "E010").is_some(),
            "99 must be rejected: {:?}",
            low
        );
        let high = validate_rules("api.test statusCode://600");
        assert!(
            first_error_with_code(&high, "E010").is_some(),
            "600 must be rejected: {:?}",
            high
        );
        let nan = validate_rules("api.test statusCode://abc");
        assert!(
            first_error_with_code(&nan, "E010").is_some(),
            "abc must be rejected: {:?}",
            nan
        );
    }

    #[test]
    fn test_validate_replace_status_uses_same_validator() {
        assert!(validate_rules("api.test replaceStatus://301").is_empty());
        let bad = validate_rules("api.test replaceStatus://700");
        assert!(
            first_error_with_code(&bad, "E010").is_some(),
            "700 must be rejected: {:?}",
            bad
        );
    }

    #[test]
    fn test_validate_cache_value() {
        assert!(validate_rules("api.test cache://3600").is_empty());
        assert!(validate_rules("api.test cache://no").is_empty());
        assert!(validate_rules("api.test cache://no-cache").is_empty());
        assert!(validate_rules("api.test cache://no-store").is_empty());
        // zero is a warning, not a hard error
        let zero = validate_rules_with_context("api.test cache://0", &HashMap::new());
        assert!(
            zero.errors.is_empty(),
            "cache://0 should not be a hard error"
        );
        assert!(
            zero.warnings
                .iter()
                .any(|w| w.code.as_deref() == Some("E011")),
            "cache://0 should warn: {:?}",
            zero.warnings
        );
        let nan = validate_rules("api.test cache://abc");
        assert!(
            first_error_with_code(&nan, "E011").is_some(),
            "cache://abc must be rejected: {:?}",
            nan
        );
    }

    #[test]
    fn test_validate_delay_value() {
        assert!(validate_rules("api.test reqDelay://0").is_empty());
        assert!(validate_rules("api.test reqDelay://1000").is_empty());
        assert!(validate_rules("api.test resDelay://250").is_empty());
        let neg = validate_rules("api.test reqDelay://-1");
        assert!(
            first_error_with_code(&neg, "E012").is_some(),
            "negative delay must be rejected: {:?}",
            neg
        );
        let nan = validate_rules("api.test resDelay://abc");
        assert!(
            first_error_with_code(&nan, "E012").is_some(),
            "delay abc must be rejected: {:?}",
            nan
        );
    }

    #[test]
    fn test_validate_speed_value() {
        assert!(validate_rules("api.test reqSpeed://1024").is_empty());
        assert!(validate_rules("api.test resSpeed://2048").is_empty());
        let zero = validate_rules("api.test reqSpeed://0");
        assert!(
            first_error_with_code(&zero, "E013").is_some(),
            "speed 0 must be rejected: {:?}",
            zero
        );
        let nan = validate_rules("api.test resSpeed://abc");
        assert!(
            first_error_with_code(&nan, "E013").is_some(),
            "speed abc must be rejected: {:?}",
            nan
        );
    }

    #[test]
    fn test_validate_http_method() {
        assert!(validate_rules("api.test method://POST").is_empty());
        // lowercase is normalized and accepted
        assert!(validate_rules("api.test method://get").is_empty());
        // unknown method surfaces a warning (not a hard error by design)
        let bad = validate_rules_with_context("api.test method://FOO", &HashMap::new());
        assert!(
            bad.warnings
                .iter()
                .any(|w| w.code.as_deref() == Some("E015")),
            "unknown method should warn: {:?}",
            bad.warnings
        );
    }

    #[test]
    fn test_validate_dns_ip() {
        assert!(validate_rules("api.test dns://192.168.1.1").is_empty());
        assert!(validate_rules("api.test dns://::1").is_empty());
        assert!(!validate_rules("api.test dns://https://dns.example/dns-query").is_empty());
        assert!(
            validate_rules("api.test dns://https://dns.example/dns-query?ip=192.0.2.1").is_empty()
        );
        let bad = validate_rules("api.test dns://999.1.1.1");
        assert!(
            first_error_with_code(&bad, "E016").is_some(),
            "invalid ip must be rejected: {:?}",
            bad
        );
    }

    #[test]
    fn test_validate_host_port_valid() {
        assert!(validate_rules("api.test host://example.com:8080").is_empty());
        assert!(validate_rules("api.test host://127.0.0.1:3000").is_empty());
        assert!(validate_rules("api.test host://example.com").is_empty());
        // bare IPv6 host (no port) must be accepted, not misread as host:port
        assert!(
            validate_rules("api.test host://::1").is_empty(),
            "bare ipv6 should pass"
        );
        assert!(
            validate_rules("api.test host://2001:db8::1").is_empty(),
            "bare ipv6 with multiple colons should pass"
        );
        // bracketed IPv6 with explicit port
        assert!(
            validate_rules("api.test host://[::1]:8080").is_empty(),
            "bracketed ipv6 port should pass"
        );
        assert!(validate_rules("api.test xhost://example.com:443").is_empty());
    }

    #[test]
    fn test_validate_host_port_out_of_range() {
        let big = validate_rules("api.test host://example.com:70000");
        assert!(
            first_error_with_code(&big, "E017").is_some(),
            "port 70000 must be rejected: {:?}",
            big
        );
    }

    #[test]
    fn test_validate_host_port_zero_rejected() {
        let zero = validate_rules("api.test host://example.com:0");
        assert!(
            first_error_with_code(&zero, "E017").is_some(),
            "port 0 must be rejected: {:?}",
            zero
        );
    }

    #[test]
    fn test_validate_host_port_non_numeric_rejected() {
        let nan = validate_rules("api.test host://example.com:abc");
        assert!(
            first_error_with_code(&nan, "E017").is_some(),
            "non-numeric port must be rejected: {:?}",
            nan
        );
    }

    #[test]
    fn test_validate_host_port_empty_rejected() {
        let empty = validate_rules("api.test host://example.com:");
        assert!(
            first_error_with_code(&empty, "E017").is_some(),
            "empty port must be rejected: {:?}",
            empty
        );
    }

    #[test]
    fn test_validate_host_port_bracketed_ipv6_bad_port() {
        let bad = validate_rules("api.test host://[::1]:0");
        assert!(
            first_error_with_code(&bad, "E017").is_some(),
            "bracketed ipv6 with port 0 must be rejected: {:?}",
            bad
        );
        let nan = validate_rules("api.test host://[::1]:abc");
        assert!(
            first_error_with_code(&nan, "E017").is_some(),
            "bracketed ipv6 with non-numeric port must be rejected: {:?}",
            nan
        );
    }

    // ---------------------------------------------------------------------
    // Coverage for previously untested error/warning codes.
    //
    // These lock the *observable* behaviour of `create_detailed_parse_error`
    // and the value validators so that the syntax contract surfaced to the
    // editor / API cannot silently regress.
    // ---------------------------------------------------------------------

    #[test]
    fn test_e001_no_protocol_reports_code_and_range() {
        // Two bare tokens, neither is a protocol op -> "No protocol found".
        let errors = validate_rules("example.com another.com");
        let err = first_error_with_code(&errors, "E001")
            .unwrap_or_else(|| panic!("expected E001, got {:?}", errors));
        assert_eq!(err.severity, ParseErrorSeverity::Error);
        assert_eq!(err.line, 1);
        // Range should point at the second token, not column 0.
        assert!(err.start_column > 1, "E001 should point past the pattern");
        assert!(err.end_column >= err.start_column);
        assert!(
            err.suggestion
                .as_deref()
                .map(|s| s.contains("http://") || s.contains("passthrough://"))
                .unwrap_or(false),
            "E001 suggestion should propose a protocol prefix: {:?}",
            err.suggestion
        );
    }

    #[test]
    fn test_e001_single_token_reports_code() {
        // A lone pattern with no protocol also resolves to E001.
        let errors = validate_rules("example.com");
        assert!(
            first_error_with_code(&errors, "E001").is_some(),
            "lone pattern must report E001: {:?}",
            errors
        );
    }

    #[test]
    fn test_unknown_protocol_reports_e002() {
        // An unknown / mistyped protocol op appearing after a pattern is now
        // surfaced as E002 "Unknown protocol" (previously this fell through to
        // a misleading E001 "No protocol found"). The suggestion names the
        // offending scheme.
        for (input, scheme) in [
            (
                "error5-unknown.test unknownProtocol://value",
                "unknownProtocol",
            ),
            ("error6-typo.test htpp://localhost:8000/", "htpp"),
            ("error10-similar.test request://body", "request"),
        ] {
            let errors = validate_rules(input);
            let err = first_error_with_code(&errors, "E002")
                .unwrap_or_else(|| panic!("expected E002 for `{}`, got {:?}", input, errors));
            assert_eq!(err.severity, ParseErrorSeverity::Error);
            assert!(
                err.message.contains("Unknown protocol") && err.message.contains(scheme),
                "E002 message should name the scheme `{}`: {}",
                scheme,
                err.message
            );
            assert!(
                err.suggestion
                    .as_deref()
                    .map(|s| s.contains(scheme))
                    .unwrap_or(false),
                "E002 suggestion should name the scheme `{}`: {:?}",
                scheme,
                err.suggestion
            );
            // The offending op is no longer misreported as a missing protocol.
            assert!(
                first_error_with_code(&errors, "E001").is_none(),
                "E001 should not fire once E002 is produced for `{}`: {:?}",
                input,
                errors
            );
        }
    }

    #[test]
    fn test_legacy_filter_marker_does_not_report_unknown_protocol() {
        let errors = validate_rules("*.local 127.0.0.1:3000 filter://");
        assert!(
            first_error_with_code(&errors, "E002").is_none(),
            "legacy filter:// marker should remain compatible, got: {:?}",
            errors
        );

        let rules = parse_line("*.local 127.0.0.1:3000 filter://").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].pattern, "*.local");
        assert_eq!(rules[0].protocol, Protocol::Host);
        assert_eq!(rules[0].value, "127.0.0.1:3000");
    }

    #[test]
    fn test_unknown_protocol_with_valid_protocol_still_reports_e002() {
        // P0 regression: an unknown / mistyped `<scheme>://` op must be surfaced
        // as E002 even when the SAME line already carries another valid
        // protocol. Previously the bad op was silently swallowed as a pattern
        // and the rule was accepted as valid (e.g. `host://... htp://x`).
        for (input, scheme) in [
            ("example.com host://127.0.0.1:3000 htp://x", "htp"),
            (
                "example.com http://localhost:8000/ unknownProtocol://value",
                "unknownProtocol",
            ),
            (
                "example.com reqHeaders://(X-A: 1) reqheader://(X-B: 2)",
                "reqheader",
            ),
        ] {
            let errors = validate_rules(input);
            let err = first_error_with_code(&errors, "E002")
                .unwrap_or_else(|| panic!("expected E002 for `{}`, got {:?}", input, errors));
            assert_eq!(err.severity, ParseErrorSeverity::Error);
            assert!(
                err.message.contains("Unknown protocol") && err.message.contains(scheme),
                "E002 message should name the scheme `{}`: {}",
                scheme,
                err.message
            );
            // The line must NOT parse into valid rules: the bad op blocks it.
            assert!(
                parse_line(input).is_err(),
                "line with unknown op `{}` must not parse successfully: {}",
                scheme,
                input
            );
        }
    }

    #[test]
    fn test_empty_value_for_require_value_protocol_reports_e014() {
        // An operator that needs a value but is given an empty one silently does
        // nothing at runtime, which is equivalent to the rule not taking effect.
        // Such lines must be rejected with E014 instead of being saved.
        for (input, proto) in [
            ("req-headers.test reqHeaders://", "reqHeaders"),
            ("redir.test redirect://", "redirect"),
            ("file-rule.test file://", "file"),
            ("error15-empty.test host://", "host"),
            ("status.test statusCode://", "statusCode"),
            ("body.test resBody://", "resBody"),
        ] {
            let errors = validate_rules(input);
            let err = first_error_with_code(&errors, "E014")
                .unwrap_or_else(|| panic!("expected E014 for `{}`, got {:?}", input, errors));
            assert_eq!(err.severity, ParseErrorSeverity::Error);
            assert!(
                err.message.contains("Empty value for protocol") && err.message.contains(proto),
                "E014 message should name protocol `{}`: {}",
                proto,
                err.message
            );
            assert!(
                err.suggestion
                    .as_deref()
                    .map(|s| s.contains(proto))
                    .unwrap_or(false),
                "E014 suggestion should name protocol `{}`: {:?}",
                proto,
                err.suggestion
            );
            assert!(
                parse_line(input).is_err(),
                "require-value op `{}` with empty value must not parse: {}",
                proto,
                input
            );
        }
    }

    #[test]
    fn test_header_json_object_values_are_validated() {
        let valid = r#"example.com reqHeaders://{"x-tt-env":"ppe","x-use-ppe":"1"}"#;
        assert!(
            validate_rules(valid).is_empty(),
            "valid header JSON object should not warn"
        );
        let parsed = parse_line(valid).expect("valid header JSON should parse");
        assert_eq!(parsed[0].protocol, Protocol::ReqHeaders);
        assert_eq!(parsed[0].value, r#"{"x-tt-env":"ppe","x-use-ppe":"1"}"#);

        let paren_valid = r#"example.com resHeaders://({"Cache-Control":"max-age=3600, public"})"#;
        assert!(
            validate_rules(paren_valid).is_empty(),
            "parenthesized header JSON object should not warn"
        );

        let scalar_templates = [
            r#"example.com reqHeaders://{"X-Now":${now}}"#,
            r#"example.com resHeaders://({"X-Method":${method},"X-Flag":true})"#,
            r#"example.com trailers://{"X-Encoded":${{method}},"X-Quoted":"${now}"}"#,
        ];
        for input in scalar_templates {
            assert!(
                validate_rules(input).is_empty(),
                "scalar JSON templates should validate: {input}"
            );
        }

        let value_ref = "example.com reqHeaders://{header_block}";
        assert!(
            validate_rules(value_ref).is_empty(),
            "ordinary value refs should not be treated as JSON"
        );
    }

    #[test]
    fn test_invalid_header_json_object_reports_e021() {
        for input in [
            r#"example.com reqHeaders://{"x-tt-env":}"#,
            r#"example.com reqHeaders://{"x-tt-env":${now}"#,
            r#"example.com reqHeaders://{"x-tt-env":$${now}}"#,
            r#"example.com resHeaders://{"X-Nested":{"bad":true}}"#,
            r#"example.com trailers://{}"#,
        ] {
            let errors = validate_rules(input);
            let err = first_error_with_code(&errors, "E021")
                .unwrap_or_else(|| panic!("expected E021 for `{}`, got {:?}", input, errors));
            assert_eq!(err.severity, ParseErrorSeverity::Error);
        }
    }

    #[test]
    fn test_empty_value_allowed_for_switch_protocols() {
        // Pure switch / control ops are meaningful on their own and must keep
        // accepting an empty value (they mirror the "empty" value_type set in
        // `crate::syntax`, plus `referer://` whose empty value removes the
        // header). These must NOT be flagged as E014.
        for input in [
            "del.test delete://",
            "https://passthrough.test/api/ passthrough://",
            "cors-req.test reqCors://",
            "cors-res.test resCors://",
            "tls-i.test tlsIntercept://",
            "tls-p.test tlsPassthrough://",
            "referer-remove.local 127.0.0.1:3000 referer://",
        ] {
            let errors = validate_rules(input);
            assert!(
                first_error_with_code(&errors, "E014").is_none(),
                "switch op should allow empty value (no E014) for `{}`, got: {:?}",
                input,
                errors
            );
            assert!(
                parse_line(input).is_ok(),
                "switch op with empty value should parse: {}",
                input
            );
        }
    }

    #[test]
    fn test_empty_value_reference_resolving_to_empty_is_tolerated() {
        // A data-driven reference (`resBody://{emptyValue}`) is legitimate
        // Whistle behaviour: the operator is authored with a non-empty value
        // token, and the referenced value resolving to empty at runtime must
        // NOT abort the strict config loader (regression: previously the
        // post-expansion empty value tripped the E014 check and crashed proxy
        // boot). Literal empty operators stay rejected (covered above).
        let mut values = HashMap::new();
        values.insert("emptyValue".to_string(), String::new());

        let parsed = parse_rules_with_values(
            "test-value-empty.local http://127.0.0.1:3000 resBody://{emptyValue}",
            &values,
        );
        assert!(
            parsed.is_ok(),
            "value reference resolving to empty must parse, got: {:?}",
            parsed.err()
        );

        // Sanity: a literal empty operator on the same protocol is still an error.
        let literal = parse_rules_with_values("body.test resBody://", &HashMap::new());
        assert!(
            literal.is_err(),
            "literal empty resBody:// must still be rejected"
        );
    }

    fn validate_rules_warnings(text: &str) -> Vec<ParseError> {
        validate_rules_with_context(text, &HashMap::new()).warnings
    }

    #[test]
    fn test_validate_redirect_url() {
        // Valid: full URL, protocol-relative, absolute path.
        assert!(validate_rules("r.test redirect://https://new-site.com/").is_empty());
        assert!(validate_rules("r.test redirect:////cdn.example.com/x").is_empty());
        assert!(validate_rules("r.test redirect:///local/path").is_empty());
        // Invalid: a bare word cannot be a Location.
        let e = validate_rules("r.test redirect://bareword");
        assert!(
            first_error_with_code(&e, "E018").is_some(),
            "bare redirect target must be rejected: {:?}",
            e
        );
    }

    #[test]
    fn encrypted_proxy_schemes_preserve_transport() {
        for (operator, expected) in [
            ("ProXy-HttPs://proxy.test", "https://proxy.test"),
            (
                "proxy://HTTPS://proxy.test?env=SG",
                "https://proxy.test?env=SG",
            ),
            (
                "SHADOWSOCKS://[::1]:65535?env=SG_2",
                "shadowsocks://[::1]:65535?env=SG_2",
            ),
            ("TroJan://127.0.0.1:1?env=HK", "trojan://127.0.0.1:1?env=HK"),
            (
                "proxy://TROJAN://edge-1.test:443?env=SG",
                "trojan://edge-1.test:443?env=SG",
            ),
            (
                "shadowsocks://`localhost:8388?env=SS`",
                "shadowsocks://localhost:8388?env=SS",
            ),
        ] {
            let line = format!("p.test {operator}");
            assert!(validate_rules(&line).is_empty(), "{line}");
            let rules = parse_line(&line).unwrap();
            assert_eq!(rules.len(), 1);
            assert_eq!(rules[0].protocol, Protocol::Proxy);
            assert_eq!(rules[0].value, expected);
        }
        assert!(parse_line("p.test PROXY-HTTPS://").is_err());
    }

    #[test]
    fn encrypted_proxy_requires_endpoint_and_environment() {
        for scheme in ["shadowsocks", "TrOjAn", "proxy://SHADOWSOCKS"] {
            for target in [
                "",
                "`",
                "host:80",
                "host?env=SG",
                ":443?env=SG",
                "host:0?env=SG",
                "host:+443?env=SG",
                "host:65536?env=SG",
                "host:private-test-secret?env=SG",
                "host:443?env=",
                "host:443?env=lower",
                "host:443?env=SG&password=private-test-secret",
                "host:443?env=SG#fragment",
                "host:443/path?env=SG",
                "a..b:443?env=SG",
                "999.999.999.999:443?env=SG",
                "::1:443?env=SG",
                "[invalid]:443?env=SG",
                "@host:443?env=SG",
                "user:private-test-secret@host:443?env=SG",
                "user%40host:443?env=SG",
                "(user:private-test-secret @host:443?env=SG)",
                "user:{private-test-secret}@host:443?env=SG",
            ] {
                let line = format!("p.test {scheme}://{target}");
                let err = parse_line(&line).unwrap_err();
                assert!(!err.to_string().contains("private-test-secret"));
                let result = validate_rules_with_context(&line, &HashMap::new());
                assert_eq!(result.errors.len(), 1);
                assert_eq!(result.errors[0].code.as_deref(), Some("E019"));
                assert!(!format!("{result:?}").contains("private-test-secret"));
            }
        }
    }

    #[test]
    fn test_validate_proxy_url() {
        let rule = format!(
            "p.test proxy-https://user:pass@proxy.example:443?ca-sha256={}",
            "aa".repeat(32)
        );
        assert!(validate_rules(&rule).is_empty());
        let parsed = parse_line(&rule).unwrap();
        assert_eq!(parsed[0].protocol, Protocol::Proxy);
        assert!(parsed[0]
            .value
            .starts_with("https://user:pass@proxy.example:443?ca-sha256="));
        assert!(validate_rules("p.test proxy://127.0.0.1:8006").is_empty());
        assert!(validate_rules("p.test proxy://user:pass@127.0.0.1:8888").is_empty());
        assert!(validate_rules("p.test http-proxy://127.0.0.1:8080").is_empty());
        // Bad port.
        let e = validate_rules("p.test proxy://127.0.0.1:99999");
        assert!(
            first_error_with_code(&e, "E019").is_some(),
            "out-of-range proxy port must be rejected: {:?}",
            e
        );
        let e2 = validate_rules("p.test proxy://127.0.0.1:abc");
        assert!(
            first_error_with_code(&e2, "E019").is_some(),
            "non-numeric proxy port must be rejected: {:?}",
            e2
        );
    }

    #[test]
    fn test_validate_auth_value() {
        assert!(validate_rules("a.test auth://user:password").is_empty());
        let e = validate_rules("a.test auth://useronly");
        assert!(
            first_error_with_code(&e, "E020").is_some(),
            "auth without colon must be rejected: {:?}",
            e
        );
    }

    #[test]
    fn test_validate_content_type() {
        assert!(validate_rules_warnings("t.test reqType://application/json").is_empty());
        assert!(validate_rules_warnings("t.test resType://text/html").is_empty());
        assert!(validate_rules_warnings("t.test reqType://json").is_empty());
        let w = validate_rules_warnings("t.test reqType://notamime");
        assert!(
            first_error_with_code(&w, "W005").is_some(),
            "content-type without slash must warn: {:?}",
            w
        );
    }

    #[test]
    fn test_validate_charset() {
        assert!(validate_rules_warnings("c.test reqCharset://utf-8").is_empty());
        assert!(validate_rules_warnings("c.test resCharset://gbk").is_empty());
        let w = validate_rules_warnings("c.test reqCharset://utf@8");
        assert!(
            first_error_with_code(&w, "W006").is_some(),
            "charset with stray punctuation must warn: {:?}",
            w
        );
    }

    #[test]
    fn test_validate_replace_value() {
        assert!(validate_rules_warnings("x.test reqReplace://old/new/").is_empty());
        assert!(validate_rules_warnings("x.test resReplace://oldtext/newtext/").is_empty());
        assert!(validate_rules_warnings("x.test urlReplace://old-path/new-path/").is_empty());
        assert!(validate_rules_warnings("x.test headerReplace://OldHeader/NewHeader/").is_empty());
        let w = validate_rules_warnings("x.test reqReplace://noslash");
        assert!(
            first_error_with_code(&w, "W007").is_some(),
            "replace without slash must warn: {:?}",
            w
        );
    }

    #[test]
    fn test_validate_kv_pairs() {
        assert!(validate_rules_warnings("k.test urlParams://(key=value)").is_empty());
        assert!(validate_rules_warnings("k.test urlParams://(key=value&key2=value2)").is_empty());
        assert!(validate_rules_warnings("k.test params://(param1=val1)").is_empty());
        let w = validate_rules_warnings("k.test urlParams://(keyonly)");
        assert!(
            first_error_with_code(&w, "W008").is_some(),
            "kv pair without '=' must warn: {:?}",
            w
        );
    }

    #[test]
    fn test_validate_tls_options() {
        assert!(validate_rules_warnings("s.test tlsOptions://minVersion=TLSv1.2").is_empty());
        let w = validate_rules_warnings("s.test tlsOptions://garbage");
        assert!(
            first_error_with_code(&w, "W009").is_some(),
            "tlsOptions without '=' must warn: {:?}",
            w
        );
    }

    #[test]
    fn test_validate_boolean_value() {
        assert!(validate_rules_warnings("b.test upstreamUnsafeSSL://true").is_empty());
        assert!(validate_rules_warnings("b.test upstreamUnsafeSSL://false").is_empty());
        let w = validate_rules_warnings("b.test upstreamUnsafeSSL://maybe");
        assert!(
            first_error_with_code(&w, "W010").is_some(),
            "non-boolean must warn: {:?}",
            w
        );
    }

    #[test]
    fn test_validate_attachment() {
        assert!(validate_rules_warnings("d.test attachment://filename.zip").is_empty());
        let w = validate_rules_warnings("d.test attachment://dir/file.zip");
        assert!(
            first_error_with_code(&w, "W011").is_some(),
            "attachment with path separator must warn: {:?}",
            w
        );
    }

    #[test]
    fn test_validate_breakpoint() {
        assert!(validate_rules_warnings("bp.test breakpoint://request").is_empty());
        assert!(validate_rules_warnings("bp.test breakpoint://response").is_empty());
        assert!(validate_rules_warnings("bp.test breakpoint://both").is_empty());
        let w = validate_rules_warnings("bp.test breakpoint://sometimes");
        assert!(
            first_error_with_code(&w, "W012").is_some(),
            "unknown breakpoint value must warn: {:?}",
            w
        );
    }

    #[test]
    fn test_new_validators_do_not_fire_on_valid_fixture() {
        // The canonical valid fixture must remain free of any diagnostics from
        // the newly added validators.
        let fixture = include_str!("../valid_rules.bifrost");
        let result = validate_rules_with_context(fixture, &HashMap::new());
        let new_codes = [
            "E018", "E019", "E020", "W005", "W006", "W007", "W008", "W009", "W010", "W011", "W012",
        ];
        for code in new_codes {
            assert!(
                first_error_with_code(&result.errors, code).is_none(),
                "new validator {} fired on valid fixture (errors): {:?}",
                code,
                result.errors
            );
            assert!(
                first_error_with_code(&result.warnings, code).is_none(),
                "new validator {} fired on valid fixture (warnings): {:?}",
                code,
                result.warnings
            );
        }
    }

    #[test]
    fn test_e003_no_pattern_reports_code() {
        // A line that has only a protocol-op (a filter) and no pattern.
        let errors = validate_rules("includeFilter://example.com");
        let err = first_error_with_code(&errors, "E003")
            .unwrap_or_else(|| panic!("expected E003, got {:?}", errors));
        assert_eq!(err.severity, ParseErrorSeverity::Error);
        assert!(
            err.message.contains("No pattern found"),
            "E003 message should mention missing pattern: {}",
            err.message
        );
        assert!(
            err.suggestion
                .as_deref()
                .map(|s| s.contains("pattern"))
                .unwrap_or(false),
            "E003 suggestion should mention pattern: {:?}",
            err.suggestion
        );
    }

    #[test]
    fn test_e004_invalid_regex_reports_code_and_range() {
        // Unclosed character class is a genuinely invalid regex pattern.
        let errors = validate_rules("/[invalid[regex/ http://localhost:8000/");
        let err = first_error_with_code(&errors, "E004")
            .unwrap_or_else(|| panic!("expected E004, got {:?}", errors));
        assert_eq!(err.severity, ParseErrorSeverity::Error);
        assert!(
            err.message.contains("Invalid"),
            "E004 message should mention invalid pattern/regex: {}",
            err.message
        );
        // The range should cover the /.../ regex token.
        assert!(err.start_column >= 1);
        assert!(err.end_column > err.start_column);
    }

    #[test]
    fn test_w004_invalid_filter_value_is_warning() {
        // An invalid filter value emits a non-blocking W004 warning while the
        // rule itself still parses.
        let result = validate_rules_with_context(
            "example.com host://127.0.0.1:3000 includeFilter://`(`",
            &HashMap::new(),
        );
        let warn = result
            .warnings
            .iter()
            .find(|w| w.code.as_deref() == Some("W004"))
            .unwrap_or_else(|| panic!("expected W004 warning, got {:?}", result.warnings));
        assert_eq!(warn.severity, ParseErrorSeverity::Warning);
    }

    #[test]
    fn test_cache_zero_and_method_use_warning_severity() {
        // Documents an intentional quirk: a handful of value validators carry an
        // `Exxx` code but `Warning` severity (so they do NOT block a save).
        // Locking it prevents an accidental severity flip during refactors.
        let cache_zero = validate_rules_with_context("example.com cache://0", &HashMap::new());
        let e011 = cache_zero
            .warnings
            .iter()
            .find(|w| w.code.as_deref() == Some("E011"))
            .unwrap_or_else(|| panic!("cache://0 should warn with E011: {:?}", cache_zero));
        assert_eq!(e011.severity, ParseErrorSeverity::Warning);
        assert!(
            cache_zero.valid,
            "cache://0 is a warning and must not invalidate the rule set"
        );

        let bad_method = validate_rules_with_context("example.com method://FOO", &HashMap::new());
        let e015 = bad_method
            .warnings
            .iter()
            .find(|w| w.code.as_deref() == Some("E015"))
            .unwrap_or_else(|| panic!("unknown method should warn with E015: {:?}", bad_method));
        assert_eq!(e015.severity, ParseErrorSeverity::Warning);
        assert!(bad_method.valid, "unknown method is only a warning");
    }

    #[test]
    fn test_blocking_value_error_invalidates_rule_set() {
        // Contrast with the warning-severity quirk above: a real value error
        // (non-numeric status code) is an Error and flips `valid` to false.
        let result = validate_rules_with_context("example.com statusCode://nope", &HashMap::new());
        let e010 = result
            .errors
            .iter()
            .find(|e| e.code.as_deref() == Some("E010"))
            .unwrap_or_else(|| panic!("expected E010 error: {:?}", result));
        assert_eq!(e010.severity, ParseErrorSeverity::Error);
        assert!(!result.valid, "a blocking value error must invalidate");
    }
}

#[cfg(test)]
mod network_directives {
    use super::*;
    #[test]
    fn standalone_switch_errors_do_not_recommend_a_matcher() {
        for text in ["enable://", "* disable://processInfo", "enable://unknown"] {
            let errors = validate_rules(text);
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].code.as_deref(), Some("E022"));
            let help = errors[0].suggestion.as_deref().unwrap();
            assert!(help.contains("without a matcher"));
            assert!(!help.contains("<pattern>"));
        }
    }

    #[test]
    fn standalone_switches_and_typed_declarations() {
        for text in [
            "enable://processInfo",
            "disable://processInfo",
            "enable://sniff,processInfo",
            "disable://subscription|autoSelect",
            "a node://http://127.0.0.1:9000",
            "a node://http://proxy.example:8080?env=PLAIN_1",
            "a node://https://proxy.example:443?env=TLS_1",
            "a node://trojan://[::1]:443?env=ONE",
            "v subscribe://https://example.test/v",
            "v subscribe://http://127.0.0.1/list|2",
            "set://v select://a",
        ] {
            let rules = parse_rules(text).unwrap();
            assert_eq!(rules.len(), 1, "{text}");
            assert!(!rules[0].matcher.matches("http://a/", "a", "/").matched);
            assert_eq!(rules[0].priority(), 0);
            assert!(!rules[0].is_negated());
            assert!(
                validate_rules(text).is_empty(),
                "{text} {:?}",
                validate_rules(text)
            );
        }
        for text in [
            "enable://",
            "disable://bogus",
            "disable://",
            "example.test enable://processInfo",
            "enable://processInfo,",
            "disable://processInfo extra",
            "enable://processInfo disable://sniff",
            "enable://sniff host://a",
            "* disable://processInfo",
            "a node://bad",
            "a node://http://user@host",
            "a node://https://user@host?env=ONE",
            "a node://https://host?env=",
            "a node://https://host?env=lower",
            "a node://https://host?env=ONE&env=TWO",
            "a node://https://host?pin-sha256=value",
            "a node://https://host/path?env=ONE",
            "a node://https://host?env=ONE#fragment",
            "a node://other://host",
            "a node://trojan://a:123",
            "a subscribe://http://remote.test/data",
            "a subscribe://https://a|1",
            "a subscribe://bad",
            "set://* select://east",
            "* select://",
            "* select://a.b",
            "host://localhost",
        ] {
            assert!(parse_rules(text).is_err(), "{text}");
        }
        for endpoint in [
            "127.0.0.1:5555",
            "tcp://[::1]:8053",
            "tls://127.0.0.1:853?name=resolver.test",
            "https://127.0.0.1:8443/dns-query",
        ] {
            assert!(
                validate_rules(&format!("*.test dns://{endpoint}")).is_empty(),
                "{endpoint}"
            );
        }
    }
}
