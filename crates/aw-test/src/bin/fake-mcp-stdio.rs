//! A fake MCP server on standard input and output, for aw's tests: the
//! tools of [`aw_test::mcp::answer`], and a `ping` to the client before it
//! lists them, to check the client answers server requests.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() {
    eprintln!("fake MCP server ready");
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut stdout = std::io::stdout();
    let mut send = |message: &Value| {
        let _ = writeln!(stdout, "{message}");
        let _ = stdout.flush();
    };
    let mut pinged = false;
    while let Some(Ok(line)) = lines.next() {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message["method"] == "tools/list" && !pinged {
            pinged = true;
            send(&json!({"jsonrpc": "2.0", "id": "ping-1", "method": "ping"}));
            match lines.next() {
                Some(Ok(reply)) if reply.contains(r#""id":"ping-1""#) && reply.contains(r#""result""#) => {}
                _ => {
                    eprintln!("the client did not answer the ping");
                    return;
                }
            }
        }
        if let Some(reply) = aw_test::mcp::answer(&message) {
            send(&reply);
        }
    }
}
