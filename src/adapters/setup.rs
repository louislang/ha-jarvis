//! The server of the setup page in setup mode, with the check of the peer and of the setup code.

use std::io;
use std::net::IpAddr;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Form;
use axum::Router;
use axum::extract::ConnectInfo;
use axum::extract::Request;
use axum::extract::State;
use axum::http::StatusCode;
use axum::middleware;
use axum::middleware::Next;
use axum::response::Html;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio::sync::Notify;

use crate::ports::CheckFailure;
use crate::ports::Service;
use crate::ports::Setup;
use crate::ports::SetupForm;

/// The setup page.
const PAGE: &str = include_str!("setup.html");

/// What the route of the setup page uses.
struct Page {
    /// Checks and saves each form.
    setup: Arc<dyn Setup>,
    /// The setup code that each save needs.
    code: String,
    /// Lets one save run at a time.
    saving: Mutex<()>,
    /// Ends `serve` after a save.
    saved: Notify,
}

impl Page {
    /// The page of `setup` and the setup code `code`, before a save.
    fn new(setup: Arc<dyn Setup>, code: String) -> Arc<Self> {
        Arc::new(Self {
            setup,
            code,
            saving: Mutex::new(()),
            saved: Notify::new(),
        })
    }
}

/// Serves the setup page on `listener` until a save of `setup` with `code` succeeds.
///
/// # Errors
///
/// The server fails.
pub async fn serve(listener: TcpListener, setup: Arc<dyn Setup>, code: String) -> io::Result<()> {
    let page = Page::new(setup, code);
    let app = router(Arc::clone(&page)).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move { page.saved.notified().await })
        .await
}

/// The route `/` of `page`, behind the check of the peer.
fn router(page: Arc<Page>) -> Router {
    Router::new()
        .route("/", routing::get(Html(PAGE)).post(save))
        .layer(middleware::from_fn(guard))
        .with_state(page)
}

/// Runs `next` only for a peer on a local network, else gives 403.
async fn guard(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    if local(peer.ip()) {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

/// Whether `address` is a loopback, private (RFC 1918), link-local or IPv6 unique-local address,
/// also as an IPv4-mapped IPv6 address.
fn local(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

/// Gives `form` to the setup when its code is the setup code, one save at a time. 403 for a wrong
/// code, 422 with a line for each failed check, and 200 after the save, which ends `serve`.
async fn save(State(page): State<Arc<Page>>, Form(form): Form<SetupForm>) -> Response {
    if form.code != page.code {
        return (StatusCode::FORBIDDEN, "Wrong setup code.").into_response();
    }
    let _saving = page.saving.lock().await;
    match page.setup.save(form).await {
        Ok(()) => {
            page.saved.notify_one();
            (StatusCode::OK, "Saved. Jarvis starts again.").into_response()
        }
        Err(failures) => {
            let lines: Vec<String> = failures.into_iter().map(line).collect();
            (StatusCode::UNPROCESSABLE_ENTITY, lines.join("\n")).into_response()
        }
    }
}

/// The line of a failed check. It names the service and no value of the form.
fn line((service, failure): (Service, CheckFailure)) -> String {
    let name = match service {
        Service::Home => "Home Assistant",
        Service::OpenAi => "OpenAI",
        Service::Plex => "Plex",
        Service::Mqtt => "MQTT",
    };
    let problem = match failure {
        CheckFailure::Refused => "the token is refused",
        CheckFailure::Unreachable => "the service does not answer",
    };
    format!("{name}: {problem}.")
}

#[cfg(test)]
mod tests {
    use axum::extract::connect_info::MockConnectInfo;
    use axum::http::StatusCode;
    use axum::http::header;
    use tokio::task::JoinHandle;

    use super::*;
    use crate::testing::fakes::FakeSetup;

    /// The setup code of the test server.
    const CODE: &str = "secret";

    /// The fields of `SetupForm`.
    const FIELDS: &str = "code ha_url ha_token openai_key plex_url plex_token mqtt_url \
                          mqtt_username mqtt_password";

    /// The forms that `setup` recorded.
    fn forms(setup: &FakeSetup) -> Vec<SetupForm> {
        setup.forms.lock().expect("no test panicked").clone()
    }

    /// Serves `setup` on a local port, and gives the URL and the task of `serve`.
    async fn start(setup: Arc<FakeSetup>) -> anyhow::Result<(String, JoinHandle<io::Result<()>>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/", listener.local_addr()?);
        Ok((url, tokio::spawn(serve(listener, setup, CODE.to_owned()))))
    }

    /// The status and the text of the answer to a `POST` of a form with `code`.
    async fn post(url: &str, code: &str) -> anyhow::Result<(StatusCode, String)> {
        let body = format!(
            "code={code}&ha_url=http%3A%2F%2Fha.test%3A8123&ha_token=ha-secret\
             &openai_key=sk-secret&plex_url="
        );
        let request = reqwest::Client::new().post(url).body(body);
        let request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        let response = request.send().await?;
        Ok((response.status(), response.text().await?))
    }

    /// AC-27.5-1.
    #[tokio::test]
    async fn ac_27_5_1_page_has_each_field_of_the_form() -> anyhow::Result<()> {
        let (url, _) = start(Arc::default()).await?;
        let response = reqwest::get(url).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let html = response.text().await?;
        for field in FIELDS.split_whitespace() {
            let input = format!(r#"name="{field}""#);
            assert!(html.contains(&input), "the page has no {input}");
        }
        assert!(html.contains(r#"value="http://homeassistant.local:8123""#));
        Ok(())
    }

    /// The addresses that `local` accepts.
    const LOCAL: &str = "10.0.0.1 172.16.0.1 192.168.1.2 169.254.0.1 ::1 fd00::1 fe80::1 \
                         ::ffff:192.168.1.2";

    /// The addresses that `local` refuses.
    const REMOTE: &str = "8.8.8.8 172.32.0.1 2001:db8::1";

    /// Serves the routes of `setup` on a loopback port for the peer `8.8.8.8`, and gives the URL.
    async fn start_remote(setup: Arc<FakeSetup>) -> anyhow::Result<String> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/", listener.local_addr()?);
        let page = Page::new(setup, CODE.to_owned());
        let app = router(page).layer(MockConnectInfo(SocketAddr::from(([8, 8, 8, 8], 1))));
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(url)
    }

    /// AC-27.5-2.
    #[tokio::test]
    async fn ac_27_5_2_only_a_local_peer_reaches_the_page() -> anyhow::Result<()> {
        for address in LOCAL.split_whitespace() {
            assert!(local(address.parse()?), "{address} is not local");
        }
        for address in REMOTE.split_whitespace() {
            assert!(!local(address.parse()?), "{address} is local");
        }
        let setup = Arc::new(FakeSetup::default());
        let url = start_remote(Arc::clone(&setup)).await?;
        assert_eq!(reqwest::get(&url).await?.status(), StatusCode::FORBIDDEN);
        assert_eq!(post(&url, CODE).await?.0, StatusCode::FORBIDDEN);
        assert_eq!(forms(&setup), Vec::new());
        Ok(())
    }

    /// AC-27.5-3.
    #[tokio::test]
    async fn ac_27_5_3_wrong_code_gives_403_and_no_save() -> anyhow::Result<()> {
        let setup = Arc::new(FakeSetup::default());
        let (url, _) = start(Arc::clone(&setup)).await?;
        let refused = (StatusCode::FORBIDDEN, "Wrong setup code.".to_owned());
        assert_eq!(post(&url, "wrong").await?, refused);
        assert_eq!(forms(&setup), Vec::new());
        Ok(())
    }

    /// AC-27.5-4.
    #[tokio::test]
    async fn ac_27_5_4_failed_check_gives_422_and_serve_continues() -> anyhow::Result<()> {
        let setup = Arc::new(FakeSetup {
            failures: vec![(Service::Home, CheckFailure::Refused)],
            ..FakeSetup::default()
        });
        let (url, server) = start(Arc::clone(&setup)).await?;
        let answer = post(&url, CODE).await?;
        let line = "Home Assistant: the token is refused.".to_owned();
        assert_eq!(answer, (StatusCode::UNPROCESSABLE_ENTITY, line));
        let form = SetupForm {
            code: CODE.to_owned(),
            ha_url: "http://ha.test:8123".to_owned(),
            ha_token: "ha-secret".to_owned(),
            openai_key: "sk-secret".to_owned(),
            ..SetupForm::default()
        };
        assert_eq!(forms(&setup), vec![form]);
        assert_eq!(reqwest::get(&url).await?.status(), StatusCode::OK);
        assert!(!server.is_finished(), "serve returned");
        Ok(())
    }

    /// AC-27.5-5.
    #[tokio::test]
    async fn ac_27_5_5_save_gives_200_and_serve_returns() -> anyhow::Result<()> {
        let (url, server) = start(Arc::default()).await?;
        let saved = (StatusCode::OK, "Saved. Jarvis starts again.".to_owned());
        assert_eq!(post(&url, CODE).await?, saved);
        server.await??;
        Ok(())
    }
}
