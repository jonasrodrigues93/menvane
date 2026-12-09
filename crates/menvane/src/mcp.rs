use crate::{
    config::AppConfig,
    paths::Paths,
    protocol::{self, Request},
};
use anyhow::Result;
use menvane_gateway::Gateway;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::time::Duration;

pub trait ToolBackend {
    fn call(&self, request: &Request) -> Result<Value>;
}

pub struct SocketBackend<'a> {
    pub paths: &'a Paths,
    pub timeout: Duration,
}

impl ToolBackend for SocketBackend<'_> {
    fn call(&self, request: &Request) -> Result<Value> {
        let reply = protocol::call(&self.paths.socket(), request, Some(self.timeout))?;
        if reply.ok {
            Ok(reply.data.unwrap_or(Value::Null))
        } else {
            anyhow::bail!("{}", reply.error.unwrap_or_default())
        }
    }
}

pub struct DirectBackend<'a> {
    pub paths: &'a Paths,
    pub config: &'a AppConfig,
    pub gateway: Option<&'a Gateway>,
}

impl ToolBackend for DirectBackend<'_> {
    fn call(&self, request: &Request) -> Result<Value> {
        let Some(gateway) = self.gateway else {
            anyhow::bail!("gateway indisponível");
        };
        crate::search::run(self.paths, self.config, gateway, request)
    }
}

pub fn tool_request(name: &str, args: &Value) -> Option<Request> {
    let string = |key: &str| args[key].as_str().unwrap_or_default().to_string();
    match name {
        "search_episodes" => Some(Request::Search { kind: "episodes".into(), query: string("query"), limit: None }),
        "get_episode" => Some(Request::GetEpisode { id: string("id") }),
        "open_turn" => Some(Request::OpenTurn {
            id: string("id"),
            start: args["start"].as_u64().and_then(|x| usize::try_from(x).ok()),
            count: args["count"].as_u64().and_then(|x| usize::try_from(x).ok()),
        }),
        _ => None,
    }
}

pub fn handle_message(message: &Value, backend: &dyn ToolBackend) -> Option<Value> {
    let id = message.get("id")?;
    let method = message["method"].as_str().unwrap_or_default();
    let response = match method {
        "initialize" => {
            let version = match message["params"]["protocolVersion"].as_str() {
                Some(v @ ("2024-11-05" | "2025-03-26")) => v,
                Some(v) if v.starts_with("202") => v,
                _ => "2024-11-05",
            };
            json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":"menvane","version":env!("CARGO_PKG_VERSION")}}})
        }
        "ping" => json!({"jsonrpc":"2.0","id":id,"result":{}}),
        "tools/list" => json!({"jsonrpc":"2.0","id":id,"result":{"tools":[
            {
                "name":"search_episodes",
                "description":"Search past episodes by meaning and by exact terms (file paths, ports, ids, error names). The query is a natural language sentence or question describing what you want to remember; exact terms in it are matched too. It is not an episode id: ids shown in search results or injected context can be passed to get_episode.",
                "inputSchema":{"type":"object","properties":{"query":{"type":"string","description":"Natural language sentence or question describing what you want to remember, optionally with exact terms such as a path, port or id; not an episode id"}},"required":["query"]}
            },
            {
                "name":"get_episode",
                "description":"Retrieve a past episode by its id (e.g. e-5kwmet) shown in search results or injected context. Returns metadata and full markdown content.",
                "inputSchema":{"type":"object","properties":{"id":{"type":"string","description":"Episode id shown in search results or injected context (e.g. e-5kwmet)"}},"required":["id"]}
            },
            {
                "name":"open_turn",
                "description":"Inspect raw turn event transcripts and tool outputs for historical diagnosis. Use the turn or episode id shown in injected context (e.g. e-5kwmet).",
                "inputSchema":{"type":"object","properties":{"id":{"type":"string","description":"Turn or episode id (e.g. e-5kwmet)"},"start":{"type":"integer"},"count":{"type":"integer"}},"required":["id"]}
            }
        ]}}),
        "tools/call" => {
            let params = &message["params"];
            let args = &params["arguments"];
            let request = tool_request(params["name"].as_str().unwrap_or_default(), args);
            match request {
                Some(req) => match backend.call(&req) {
                    Ok(val) => {
                        let text = val
                            .as_str()
                            .or_else(|| val.get("text").and_then(|v| v.as_str()))
                            .map(String::from)
                            .unwrap_or_else(|| val.to_string());
                        json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":text}]}})
                    }
                    Err(err) => {
                        json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":err.to_string()}],"isError":true}})
                    }
                },
                None => {
                    json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"ferramenta desconhecida"}],"isError":true}})
                }
            }
        }
        _ => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"método desconhecido"}}),
    };
    Some(response)
}

pub fn run(paths: &Paths) -> Result<()> {
    let config = crate::config::AppConfig::load(paths)?;
    let backend = SocketBackend { paths, timeout: Duration::from_millis(config.delivery.timeout_ms) };
    let stdin = io::stdin();
    let mut output = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(response) = handle_message(&message, &backend) else { continue };
        writeln!(output, "{response}")?;
        output.flush()?;
    }
    Ok(())
}
