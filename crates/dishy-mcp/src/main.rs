//! Lets an AI agent see how a Starlink dish is doing, from anywhere, over MCP.

mod starlink;
mod store;
mod web;

use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use serde_json::Value;
use starlink::Starlink;
use std::io::IsTerminal;
use std::path::Path;
use std::sync::{Arc, Mutex};
use store::Store;

#[derive(Clone)]
struct Server(Arc<Mutex<Starlink>>);

impl Server {
    async fn run(
        &self,
        job: impl FnOnce(&Mutex<Starlink>) -> Result<Value, String> + Send + 'static,
    ) -> Result<String, String> {
        let starlink = self.0.clone();
        let done = tokio::task::spawn_blocking(move || job(&starlink)).await;
        done.map_err(|_| "the server hit an internal error".to_owned())?
            .map(|value| value.to_string())
    }

    async fn ask(&self, ask: fn(&mut Starlink) -> Result<Value, String>) -> Result<String, String> {
        self.run(move |s| ask(&mut *s.lock().map_err(|_| "the server hit an internal error")?))
            .await
    }
}

#[tool_router]
impl Server {
    #[tool(
        description = "How the Starlink dish is doing now: reachable or not, outage, uptime, latency, packet loss, traffic in use, alerts, and whether it is aligned. Traffic in use is not the connection's speed; use the speed test for that.",
        annotations(read_only_hint = true)
    )]
    async fn starlink_status(&self) -> Result<String, String> {
        self.ask(Starlink::status).await
    }

    #[tool(
        description = "What blocks the dish's view of the sky: the share of sky obstructed, and which compass directions are blocked and how high up.",
        annotations(read_only_hint = true)
    )]
    async fn starlink_obstructions(&self) -> Result<String, String> {
        self.ask(Starlink::obstructions).await
    }

    #[tool(
        description = "Whether the dish points where Starlink wants it, and how to move it if not. Trust `aligned`: a dish can be well off its exact target and still be fine.",
        annotations(read_only_hint = true)
    )]
    async fn starlink_alignment(&self) -> Result<String, String> {
        self.ask(Starlink::alignment).await
    }

    #[tool(
        description = "The last 15 minutes: latency, packet loss, traffic and power, plus the dish's latest logged events, which can go back further.",
        annotations(read_only_hint = true)
    )]
    async fn starlink_history(&self) -> Result<String, String> {
        self.ask(Starlink::history).await
    }

    #[tool(
        description = "Data used in the latest billing cycles, and the plan's limit.",
        annotations(read_only_hint = true)
    )]
    async fn starlink_data_usage(&self) -> Result<String, String> {
        self.ask(Starlink::data_usage).await
    }

    #[tool(
        description = "Run a speed test from the Starlink router to the internet. It can use a few hundred MB of the owner's data and slows their connection while it runs, so run it only when asked to or when a speed is really needed. Limited to one every 30 minutes and four a day. Takes up to a minute; if the state is still `running`, call starlink_speed_test_result a little later.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn starlink_run_speed_test(&self) -> Result<String, String> {
        self.run(starlink::run_speed_test).await
    }

    #[tool(
        description = "The latest speed test's result, from the last day. Starts nothing.",
        annotations(read_only_hint = true)
    )]
    async fn starlink_speed_test_result(&self) -> Result<String, String> {
        self.ask(Starlink::speed_test_result).await
    }
}

#[tool_handler]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("starlink", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Reports on the owner's Starlink dish. It cannot reboot, move or reconfigure anything.",
            )
    }
}

fn add_login(path: &str) -> Result<(), String> {
    let store = Store::load()?;
    let session = store.read_login_file(Path::new(path))?;
    if !session.is_signed_in() {
        return Err("That file does not hold a finished sign-in.".into());
    }
    {
        let _held = store.lock()?;
        store.save_login(&session)?;
    }
    println!("Login saved. Asking Starlink about your dish from here...\n");
    let status = Starlink::new(store).status()?;
    println!(
        "{}",
        serde_json::to_string_pretty(&status).map_err(|e| e.to_string())?
    );
    if status["reachable_now"] == true {
        println!("\nIt works from this machine. You can delete {path} now.");
        Ok(())
    } else {
        Err("\nThe login works, but the dish could not be reached. See `why` above.".into())
    }
}

fn serve() -> Result<(), String> {
    let server = Server(Arc::new(Mutex::new(Starlink::new(Store::load()?))));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    runtime.map_err(|e| e.to_string())?.block_on(async {
        let running = server
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|e| e.to_string())?;
        running.waiting().await.map(drop).map_err(|e| e.to_string())
    })
}

fn serve_web(options: web::Options) -> Result<(), String> {
    let server = Server(Arc::new(Mutex::new(Starlink::new(Store::load()?))));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    runtime
        .map_err(|e| e.to_string())?
        .block_on(web::serve(options, move || server.clone()))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = match args[..] {
        ["setup"] => Store::create().map(|store| {
            println!(
                "Ready. On your own computer, run:\n\n  starlink-login {}\n",
                store.public_key()
            );
            println!("That key is safe to share. The private half stays on this machine.");
        }),
        ["add-login", path] => add_login(path),
        ["web", ref options @ ..] => web::Options::read(options).and_then(serve_web),
        [] if !std::io::stdin().is_terminal() => serve(),
        _ => Err(
            "Usage:\n  starlink-mcp setup             make this server's key\n  \
             starlink-mcp add-login <file>  store a login and try it\n  \
             starlink-mcp                   serve MCP over stdio, started by an agent\n  \
             starlink-mcp web --host <name> --team <name> --aud <tag> [--port 8788]\n  \
             \x20                              serve MCP behind a Cloudflare Tunnel and Access"
                .into(),
        ),
    };
    if let Err(error) = outcome {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
