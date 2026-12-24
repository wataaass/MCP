//! Turns one server entry of a client's configuration into a wrapped one, and back.
//!
//! The way back needs no saved state: a wrapped entry still holds everything the original had.

use crate::json::Json;

/// Prefix of the environment variables that carry what must not show up in the arguments.
const VAR: &str = "RESULTLENS_";

/// How to wrap an entry.
#[derive(Clone, Copy)]
pub struct How<'a> {
    pub exe: &'a str,
    pub name: &'a str,
    /// Add `--lazy`.
    pub lazy: bool,
    /// Whether this is for Cline.
    pub cline: bool,
}

/// Wraps an entry, or says why it is left alone.
pub fn wrap(how: How, entry: &Json) -> Result<Json, String> {
    if let Some(inner) = nested(entry) {
        return Ok(replace_nested(entry, wrap(how, inner)?));
    }
    let Json::Obj(members) = entry else { return Err("it is not a server entry".into()) };
    if is_wrapped(entry) {
        return Err("already wrapped".into());
    }
    let mut args = vec!["wrap".to_owned(), "--name".into(), how.name.into()];
    if how.lazy {
        args.push("--lazy".into());
    }
    let mut out: Vec<(String, Json)> = Vec::new();
    if let Some(command) = entry.get("command") {
        args.push("--".into());
        args.push(command.as_str().ok_or("its command is not text")?.to_owned());
        args.extend(strings(entry.get("args")).ok_or("its arguments are not text")?);
        out.extend(members.iter().filter(|(k, _)| k != "args").cloned());
    } else if let Some(url) = entry.get("url").and_then(Json::as_str) {
        remote(entry, how.cline)?;
        let mut env = match entry.get("env") {
            Some(Json::Obj(env)) => env.clone(),
            _ => Vec::new(),
        };
        if may_hold_key(url) {
            let var = add_var(&mut env, "URL", url);
            args.extend(["--url-env".to_owned(), var]);
        } else {
            args.extend(["--url".to_owned(), url.to_owned()]);
        }
        for (header, value) in pairs(entry.get("headers")).ok_or("its headers are not text")? {
            let var = add_var(&mut env, &header, &value);
            args.extend(["--header-env".to_owned(), format!("{header}={var}")]);
        }
        for (key, value) in members {
            match key.as_str() {
                "url" => out.push(("command".into(), Json::Null)),
                "type" | "transportType" => out.push((key.clone(), Json::str("stdio"))),
                "headers" | "env" => {}
                _ => out.push((key.clone(), value.clone())),
            }
        }
        if !env.is_empty() {
            out.push(("env".into(), Json::Obj(env)));
        }
    } else {
        return Err("it has neither a command nor a URL".into());
    }
    put_command(&mut out, how.exe, args);
    Ok(Json::Obj(out))
}

/// The entry as it was before `wrap`. `None` if it is not wrapped.
pub fn unwrap(entry: &Json, cline: bool) -> Option<Result<Json, String>> {
    if let Some(inner) = nested(entry) {
        return unwrap(inner, cline).map(|new| Ok(replace_nested(entry, new?)));
    }
    is_wrapped(entry).then(|| unwrap_known(entry, cline))
}

/// Cline can also keep the details of a server one level deeper.
pub fn nested(entry: &Json) -> Option<&Json> {
    entry.get("transport").filter(|t| matches!(t, Json::Obj(_)))
}

fn replace_nested(entry: &Json, new: Json) -> Json {
    let mut entry = entry.clone();
    if let Some(inner) = entry.get_mut("transport") {
        *inner = new;
    }
    entry
}

fn unwrap_known(entry: &Json, cline: bool) -> Result<Json, String> {
    let Json::Obj(members) = entry else { return Err("it is not a server entry".into()) };
    let args = strings(entry.get("args")).ok_or("its arguments are not text")?;
    let mut env = match entry.get("env") {
        Some(Json::Obj(env)) => env.clone(),
        _ => Vec::new(),
    };
    let mut url = None;
    let mut headers = Vec::new();
    let mut rest = args.into_iter().skip(1);
    while let Some(arg) = rest.next() {
        if arg == "--" {
            let command = rest.next().ok_or("it has no command")?;
            let mut out: Vec<_> = members.iter().filter(|(k, _)| k != "args").cloned().collect();
            put_command(&mut out, &command, rest.collect());
            return Ok(Json::Obj(out));
        }
        if matches!(arg.as_str(), "--read-only" | "--no-stats" | "--lazy") {
            continue;
        }
        let (flag, value) = match arg.split_once('=') {
            Some((flag, value)) => (flag.to_owned(), value.to_owned()),
            None => {
                let value = rest.next().ok_or_else(|| format!("{arg} has no value"))?;
                (arg, value)
            }
        };
        let mut take = |var: &str| {
            let at = env.iter().position(|(k, _)| k == var);
            let value = at.and_then(|i| env.remove(i).1.as_str().map(str::to_owned));
            value.ok_or_else(|| format!("the value of {var} is not in the entry; change it back by hand"))
        };
        match flag.as_str() {
            "--name" | "--threshold" | "--config" => {}
            "--url" => url = Some(value),
            "--url-env" => url = Some(take(&value)?),
            "--bearer-env" => headers.push(("Authorization".to_owned(), format!("Bearer {}", take(&value)?))),
            "--header-env" => {
                let (name, var) = value.split_once('=').ok_or("a header has no variable")?;
                headers.push((name.to_owned(), take(var)?));
            }
            "--header" => {
                let (name, value) = value.split_once(':').ok_or("a header has no value")?;
                headers.push((name.to_owned(), value.trim().to_owned()));
            }
            _ => return Err(format!("it uses {flag}, which this version does not know")),
        }
    }
    let url = url.ok_or("it has neither a command nor a URL")?;
    let mut out = Vec::new();
    for (key, value) in members {
        match key.as_str() {
            "command" => {
                out.push(("url".to_owned(), Json::str(&url)));
                if !headers.is_empty() {
                    let headers = headers.iter().map(|(k, v)| (k.clone(), Json::str(v))).collect();
                    out.push(("headers".to_owned(), Json::Obj(headers)));
                }
            }
            "type" => out.push((key.clone(), Json::str(if cline { "streamableHttp" } else { "http" }))),
            "transportType" => out.push((key.clone(), Json::str("http"))),
            "args" => {}
            "env" if env.is_empty() => {}
            "env" => out.push(("env".to_owned(), Json::Obj(env.clone()))),
            _ => out.push((key.clone(), value.clone())),
        }
    }
    Ok(Json::Obj(out))
}

pub fn is_wrapped(entry: &Json) -> bool {
    let entry = nested(entry).unwrap_or(entry);
    let command = entry.get("command").and_then(Json::as_str).unwrap_or_default();
    // Both separators, as a configuration can be looked at on another system.
    let program = command.rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase();
    let first = match entry.get("args") {
        Some(Json::Arr(args)) => args.first().and_then(Json::as_str),
        _ => None,
    };
    matches!(program.as_str(), "resultlens" | "resultlens.exe") && first == Some("wrap")
}

/// Whether two entries mean the same, whatever the order and the way to say "nothing".
pub fn same(a: &Json, b: &Json) -> bool {
    fn tidy(entry: &Json) -> Json {
        let Json::Obj(members) = entry else { return entry.clone() };
        let empty = |k: &str, v: &Json| matches!(k, "args" | "env" | "headers") && v.is_blank();
        let mut members: Vec<_> =
            members.iter().filter(|(k, v)| !empty(k, v)).map(|(k, v)| (k.clone(), tidy(v))).collect();
        members.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, value) in &mut members {
            if key == "type" && value.as_str().is_some_and(|t| t.to_ascii_lowercase().contains("http")) {
                *value = Json::str("http");
            }
        }
        Json::Obj(members)
    }
    tidy(a) == tidy(b)
}

/// The URL and headers of a remote entry.
pub fn remote(entry: &Json, cline: bool) -> Result<(String, Vec<(String, String)>), String> {
    // Cline takes a URL without a type for the old transport.
    let default = if cline { "sse" } else { "http" };
    let kind = entry.get("type").or_else(|| entry.get("transportType"));
    let kind = kind.and_then(Json::as_str).unwrap_or(default).to_ascii_lowercase();
    if !matches!(kind.as_str(), "http" | "streamable-http" | "streamablehttp") {
        return Err(format!("it uses the {kind:?} transport, which is not supported"));
    }
    for key in ["oauth", "auth", "headersHelper"] {
        if entry.get(key).is_some() {
            return Err(LOGIN.into());
        }
    }
    let url = entry.get("url").and_then(Json::as_str).ok_or("it has no URL")?;
    let headers = pairs(entry.get("headers")).ok_or("its headers are not text")?;
    Ok((url.to_owned(), headers))
}

pub const LOGIN: &str = "it needs a login through the client, which resultlens does not support yet";

/// Arguments are visible to other programs, and some services put a key into the URL.
fn may_hold_key(url: &str) -> bool {
    let path = url.splitn(4, '/').nth(3).unwrap_or_default();
    url.contains(['?', '@', '$', '#']) || path.split('/').any(|part| part.len() >= 20)
}

fn add_var(env: &mut Vec<(String, Json)>, name: &str, value: &str) -> String {
    let upper = |c: char| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' };
    let base: String = VAR.chars().chain(name.chars().map(upper)).collect();
    let mut var = base.clone();
    let mut n = 2;
    while env.iter().any(|(k, _)| *k == var) {
        var = format!("{base}_{n}");
        n += 1;
    }
    env.push((var.clone(), Json::str(value)));
    var
}

fn put_command(members: &mut Vec<(String, Json)>, command: &str, args: Vec<String>) {
    let at = members.iter().position(|(k, _)| k == "command").unwrap_or(members.len());
    members.retain(|(k, _)| k != "command");
    members.insert(at, ("command".into(), Json::str(command)));
    if !args.is_empty() {
        members.insert(at + 1, ("args".into(), Json::Arr(args.into_iter().map(Json::Str).collect())));
    }
}

fn strings(list: Option<&Json>) -> Option<Vec<String>> {
    match list {
        None | Some(Json::Null) => Some(Vec::new()),
        Some(Json::Arr(a)) => a.iter().map(|v| v.as_str().map(str::to_owned)).collect(),
        _ => None,
    }
}

fn pairs(map: Option<&Json>) -> Option<Vec<(String, String)>> {
    match map {
        None | Some(Json::Null) => Some(Vec::new()),
        Some(Json::Obj(m)) => m.iter().map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(name: &str, entry: &Json) -> Result<Json, String> {
        super::wrap(How { exe: "/opt/resultlens", name, lazy: false, cline: false }, entry)
    }

    fn unwrap(entry: &Json) -> Option<Result<Json, String>> {
        super::unwrap(entry, false)
    }

    fn json(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    #[test]
    fn wraps_commands() {
        let entry = json(
            r#"{"type":"stdio","command":"npx","args":["-y","srv","--","x"],"env":{"K":"${T}"},"timeout":5}"#,
        );
        let wrapped = wrap("a b", &entry).unwrap();
        assert_eq!(
            wrapped.to_text(),
            r#"{"type":"stdio","command":"/opt/resultlens","args":["wrap","--name","a b","--","npx","-y","srv","--","x"],"env":{"K":"${T}"},"timeout":5}"#
        );
        assert_eq!(unwrap(&wrapped).unwrap().unwrap(), entry);
        assert_eq!(wrap("a b", &wrapped).unwrap_err(), "already wrapped");
        assert!(unwrap(&entry).is_none());
    }

    #[test]
    fn wraps_remote_servers_without_showing_secrets() {
        let entry = json(
            r#"{"type":"http","url":"https://example.com/mcp","headers":{"Authorization":"Bearer hunter2","X-Key":"k","x_key":"l"},"timeout":3}"#,
        );
        let wrapped = wrap("s", &entry).unwrap();
        assert_eq!(
            wrapped.to_text(),
            r#"{"type":"stdio","command":"/opt/resultlens","args":["wrap","--name","s","--url","https://example.com/mcp","--header-env","Authorization=RESULTLENS_AUTHORIZATION","--header-env","X-Key=RESULTLENS_X_KEY","--header-env","x_key=RESULTLENS_X_KEY_2"],"timeout":3,"env":{"RESULTLENS_AUTHORIZATION":"Bearer hunter2","RESULTLENS_X_KEY":"k","RESULTLENS_X_KEY_2":"l"}}"#
        );
        assert_eq!(unwrap(&wrapped).unwrap().unwrap(), entry);

        for url in [
            "https://e.com/mcp?key=hunter2",
            "https://e.com/s/0123456789abcdef0123/mcp",
            "https://${HOST}/mcp",
        ] {
            let entry = json(&format!(r#"{{"url":"{url}"}}"#));
            let wrapped = wrap("s", &entry).unwrap();
            assert!(!wrapped.get("args").unwrap().to_text().contains("e.com"), "{url}");
            assert!(same(&unwrap(&wrapped).unwrap().unwrap(), &entry), "{url}");
        }
    }

    #[test]
    fn leaves_other_entries_alone() {
        for (entry, why) in [
            (r#"{"type":"sse","url":"https://e.com"}"#, "sse"),
            (r#"{"url":"https://e.com","oauth":{}}"#, "login"),
            (r#"{"serverUrl":"https://e.com"}"#, "neither"),
            (r#"{"command":"x","args":"y"}"#, "arguments"),
            (r#"[]"#, "not a server"),
        ] {
            let got = wrap("s", &json(entry)).unwrap_err();
            assert!(got.contains(why), "{entry}: {got}");
        }
    }

    #[test]
    fn undoes_entries_written_by_hand() {
        let entry = json(
            r#"{"command":"C:\\bin\\ResultLens.exe","args":["wrap","--name=x","--read-only","--threshold","9","--url","https://e.com","--bearer-env","T","--header","A: b"],"env":{"T":"t","OTHER":"o"}}"#,
        );
        let want =
            r#"{"url":"https://e.com","headers":{"Authorization":"Bearer t","A":"b"},"env":{"OTHER":"o"}}"#;
        assert_eq!(unwrap(&entry).unwrap().unwrap().to_text(), want);
        let entry = json(
            r#"{"command":"resultlens","args":["wrap","--name","x","--url","https://e.com","--bearer-env","T"]}"#,
        );
        assert!(unwrap(&entry).unwrap().unwrap_err().contains("by hand"));
    }

    #[test]
    fn knows_the_forms_of_cline() {
        let how = How { exe: "resultlens", name: "s", lazy: true, cline: true };
        for entry in [
            r#"{"type":"streamableHttp","url":"https://e.com/mcp","disabled":true}"#,
            r#"{"transportType":"http","url":"https://e.com/mcp"}"#,
            r#"{"transport":{"type":"stdio","command":"npx","args":["x"]},"timeout":60}"#,
            r#"{"transport":{"type":"streamableHttp","url":"https://e.com/mcp","headers":{"A":"b"}}}"#,
        ] {
            let entry = json(entry);
            let wrapped = super::wrap(how, &entry).unwrap();
            assert!(wrapped.to_text().contains(r#"["wrap","--name","s","--lazy","#), "{wrapped:?}");
            assert!(is_wrapped(&wrapped) && !wrapped.to_text().contains("ttp\""), "{wrapped:?}");
            assert_eq!(super::unwrap(&wrapped, true).unwrap().unwrap(), entry);
        }
        let old = super::wrap(how, &json(r#"{"url":"https://e.com/mcp"}"#));
        assert!(old.unwrap_err().contains("sse"));
    }
}
