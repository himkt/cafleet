use crate::agent::{fail, identity, inspect};
use crate::config::Settings;
use crate::error::{CafleetError, Result};
use crate::runtime::control::decode_strict_json;
use serde_json::{Value, json};

#[derive(clap::Args)]
pub(super) struct Args {
    operation: String,
    target: Option<String>,
    text: Option<String>,
    #[arg(long,conflicts_with_all=["params","request_id","target"])]
    file: Option<String>,
    #[arg(long, conflicts_with = "target")]
    params: Option<String>,
    #[arg(long)]
    request_id: Option<String>,
    #[arg(long)]
    cursor: Option<String>,
    #[arg(long)]
    offset: Option<u64>,
    #[arg(long)]
    length: Option<u64>,
    #[arg(long,value_parser=["utf8","base64"])]
    format: Option<String>,
    #[arg(long)]
    owner_generation: Option<i64>,
    #[arg(long)]
    json: bool,
}

fn parse(input: &str) -> Result<Value> {
    decode_strict_json(input.as_bytes()).map_err(|e| fail("invalid_request", e))
}

fn positive(id: &str) -> Result<i64> {
    id.parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| fail("invalid_request", "expected a positive ID"))
}

impl Args {
    fn params(&self) -> Result<Value> {
        let op = self.operation.as_str();
        let range = self.offset.is_some() || self.length.is_some() || self.format.is_some();
        if (range && (op != "evidence-read" || self.params.is_some() || self.file.is_some()))
            || (self.cursor.is_some()
                && (op != "inbox" || self.params.is_some() || self.file.is_some()))
        {
            return Err(fail("invalid_request", "unexpected selector"));
        }
        if let Some(params) = &self.params {
            if params.len() > 16384 {
                return Err(fail("invalid_request", "inline request exceeds 16 KiB"));
            }
            return parse(params);
        }
        let mut data = match (op, &self.target, &self.text) {
            ("inbox", None, None) => json!({}),
            ("claim-show", Some(id), None) => json!({"claim_id":positive(id)?}),
            ("event-inspect", Some(id), None) => json!({"message_id":positive(id)?}),
            ("reply", Some(id), Some(text)) if text.len() <= 16384 => {
                json!({"inbound_message_id":positive(id)?,"text":text})
            }
            ("evidence-read", Some(id), None) => json!({"evidence_id":id}),
            _ => {
                return Err(fail(
                    "invalid_request",
                    "expected an operation-specific short form, --params JSON or --file PATH",
                ));
            }
        };
        if let Some(cursor) = &self.cursor {
            data["cursor"] = json!(cursor);
        }
        if let Some(offset) = self.offset {
            data["offset"] = json!(offset);
        }
        if let Some(length) = self.length {
            data["length"] = json!(length);
        }
        if let Some(format) = &self.format {
            data["format"] = json!(format);
        }
        Ok(data)
    }

    fn invoke(&self, settings: &Settings, id: &mut Value) -> Result<Value> {
        let mut conn =
            crate::db::invocation_connection(&settings.database_url, crate::time::Deadline::new())?;
        let request = if let Some(path) = &self.file {
            if self.cursor.is_some()
                || self.offset.is_some()
                || self.length.is_some()
                || self.format.is_some()
            {
                return Err(fail(
                    "invalid_request",
                    "file contains the complete request",
                ));
            }
            parse(&super::resolve_body(None, Some(path))?)?
        } else {
            let key = match &self.request_id {
                Some(value) => value.clone(),
                None => conn.query_row("SELECT lower(hex(randomblob(16)))", [], |r| {
                    r.get::<_, String>(0)
                })?,
            };
            json!({"version":1,"request_id":key,"params":self.params()?})
        };
        *id = request["request_id"].clone();
        let operator = match self.owner_generation {
            Some(generation) => Some((
                request["fleet_id"].as_i64().ok_or_else(|| {
                    fail(
                        "invalid_request",
                        "operator requests require a fleet-bound --file",
                    )
                })?,
                generation,
            )),
            None => None,
        };
        let (actor, mut data) = identity::request(
            &conn,
            &self.operation,
            &request,
            self.file.is_none(),
            operator,
        )?;
        if self.operation == "event-inspect" {
            if identity::authenticate(&conn)? != actor {
                return Err(fail("conflict", "owner changed during event inspection"));
            }
            data = inspect::enrich_event(&mut conn, settings, &actor, data)?;
        }
        let ids = collect_ids(&data);
        let mut result = json!({"version":1,"request_id":id,"status":"ok","ids":ids,"data":data});
        if self.json {
            result["operation"] = json!(self.operation);
            result["provenance"] = json!({
                "fleet_id":actor.fleet_id, "member_id":actor.member_id,
                "run_id":actor.run_id, "owner_generation":actor.generation,
                "operator":actor.operator
            });
        }
        Ok(result)
    }
}

fn collect_ids(data: &Value) -> Value {
    let mut ids = json!({});
    if let Some(fields) = data.as_object() {
        for (name, value) in fields {
            if name.ends_with("_id") && (value.is_number() || value.is_string()) {
                ids[name] = value.clone();
            }
        }
    }
    ids
}

pub(super) fn run(settings: &Settings, args: Args) -> Result<()> {
    let mut id = Value::Null;
    match args.invoke(settings, &mut id) {
        Ok(data) => super::write_stdout(format_args!("{data}\n")),
        Err(cause) => {
            let message = cause.message();
            let code = match message.split_once(':').map(|(code, _)| code) {
                Some(
                    code @ ("invalid_request" | "forbidden" | "not_found" | "conflict"
                    | "stale_cursor" | "unsupported" | "busy" | "integrity_error"
                    | "uncertain" | "held" | "incomplete"),
                ) => code,
                _ if cause.transient_storage() => "busy",
                _ => "unavailable",
            };
            let mut error = json!({"code":code,"message":message});
            if code == "busy" {
                error["retry_after_ms"] = json!(250);
            }
            let mut result =
                json!({"version":1,"request_id":id,"status":"error","ids":{},"error":error});
            if args.json {
                result["operation"] = json!(args.operation);
            }
            Err(CafleetError::AgentResponse(result.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{
        Command,
        test_support::{isolated_cli_with, parse_cli},
    };

    #[test]
    fn evidence_read_short_form_preserves_an_opaque_id_and_byte_selectors() {
        let evidence_id = "0f63d7b877b74156a319e80683693c43";
        let Command::Agent(args) = parse_cli(&[
            "agent",
            "evidence-read",
            evidence_id,
            "--offset",
            "7",
            "--length",
            "9",
            "--format",
            "base64",
        ])
        .unwrap() else {
            panic!("expected the agent command");
        };
        assert_eq!(
            args.params().unwrap(),
            json!({"evidence_id": evidence_id, "offset": 7, "length": 9, "format": "base64"})
        );
    }

    #[test]
    fn agent_cli_reports_invalid_requests_as_one_json_line_on_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::test_support::initialized_file_conn(&dir);
        let settings = Settings::for_database(conn.path().unwrap().as_ref());
        for json_flag in [None, Some("--json")] {
            let mut args = vec!["agent", "event-inspect", "opaque"];
            args.extend(json_flag);
            let (output, _) = isolated_cli_with(&settings, &args, &[], &[]);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
            assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
            let stdout = std::str::from_utf8(&output.stdout).unwrap();
            assert_eq!(stdout.lines().count(), 1, "{args:?}: {stdout:?}");
            let response: Value = serde_json::from_str(stdout).unwrap();
            assert_eq!(response["version"], 1, "{args:?}: {response}");
            assert_eq!(response["status"], "error", "{args:?}: {response}");
            assert_eq!(
                response["error"]["code"], "invalid_request",
                "{args:?}: {response}"
            );
        }
    }
}
