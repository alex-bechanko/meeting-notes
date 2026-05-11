use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use anyhow::{Context, Result};
use chrono::{Local, NaiveDate, NaiveTime, TimeZone, Utc};
use clap::Parser;
use google_calendar3::{CalendarHub, hyper, hyper_rustls, oauth2};
use oauth2::authenticator_delegate::InstalledFlowDelegate;
use serde::Serialize;

static APPNAME: &str = "google-calendar-to-markdown";

type Hub = CalendarHub<hyper_rustls::HttpsConnector<hyper::client::connect::HttpConnector>>;

struct BrowserDelegate;

impl InstalledFlowDelegate for BrowserDelegate {
    fn present_user_url<'a>(
        &'a self,
        url: &'a str,
        _need_code: bool,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        // need_code is unneccessary here while we are hardcoding the use of a
        // InstalledFlowReturnMethod::HTTPRedirect
        Box::pin(async move {
            open::that(url).map_err(|e| format!("failed to open browser: {}", e))?;
            Ok(String::new())
        })
    }
}

/// Fetch Google Calendar events and write each as a markdown file
#[derive(Debug, Parser)]
struct Args {
    /// Date to fetch calendar events for (YYYY-MM-DD), defaults to today
    #[arg(long)]
    date: Option<NaiveDate>,

    /// Directory to write meeting markdown files to
    #[arg(long)]
    output_dir: PathBuf,

    /// Template file to use for rendering each meeting
    #[arg(long)]
    template: PathBuf,

    /// Google Calendar ID to fetch events from
    #[arg(long = "calendar", default_value = "primary")]
    calendar_id: String,

    /// Path to Google OAuth2 client secret JSON file, defaults to ~/.config/google-calendar-to-markdown/client_secret.json
    #[arg(long)]
    client_secret: Option<PathBuf>,
}

#[derive(Serialize)]
struct Attendee {
    name: Option<String>,
    email: Option<String>,
}

#[derive(Serialize)]
struct EventData {
    title: String,
    date: String,
    start_time: Option<String>,
    end_time: Option<String>,
    description: Option<String>,
    location: Option<String>,
    attendees: Vec<Attendee>,
    link: Option<String>,
}

struct App {
    hub: Hub,
    hbs: handlebars::Handlebars<'static>,
    date: NaiveDate,
    output_dir: PathBuf,
    calendar: String,
}

struct AppArgs {
    date: NaiveDate,
    output_dir: PathBuf,
    template: PathBuf,
    calendar_id: String,
    client_secret: PathBuf,
}

/// Resolves cli arguments into what the App expects
impl TryFrom<Args> for AppArgs {
    type Error = anyhow::Error;
    fn try_from(args: Args) -> std::result::Result<Self, Self::Error> {
        Ok(AppArgs {
            date: args.date.unwrap_or_else(|| Local::now().date_naive()),
            output_dir: args.output_dir,
            template: args.template,
            calendar_id: args.calendar_id,
            client_secret: args
                .client_secret
                .unwrap_or_else(default_client_secret_path),
        })
    }
}

impl App {
    async fn new(args: AppArgs) -> Result<Self> {
        let token_path = token_cache_path();

        if let Some(parent) = token_path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!(
                    "failed to create token cache directory: {}",
                    parent.display()
                )
            })?;
        }

        let secret = oauth2::read_application_secret(&args.client_secret)
            .await
            .with_context(|| {
                format!(
                    "failed to read client secret from {}",
                    args.client_secret.display()
                )
            })?;

        let auth = oauth2::InstalledFlowAuthenticator::builder(
            secret,
            oauth2::InstalledFlowReturnMethod::HTTPRedirect,
        )
        .flow_delegate(Box::new(BrowserDelegate))
        .persist_tokens_to_disk(&token_path)
        .build()
        .await
        .context("failed to complete Google OAuth2 authentication")?;

        let hub = CalendarHub::new(
            hyper::Client::builder().build(
                hyper_rustls::HttpsConnectorBuilder::new()
                    .with_native_roots()?
                    .https_or_http()
                    .enable_http1()
                    .build(),
            ),
            auth,
        );

        let template_str = std::fs::read_to_string(&args.template)
            .with_context(|| format!("failed to read template from {}", args.template.display()))?;

        let mut hbs = handlebars::Handlebars::new();
        hbs.register_escape_fn(handlebars::no_escape);
        hbs.register_template_string("meeting", &template_str)
            .context("failed to parse template")?;

        std::fs::create_dir_all(&args.output_dir).with_context(|| {
            format!(
                "failed to create output directory: {}",
                args.output_dir.display()
            )
        })?;

        Ok(App {
            hub,
            hbs,
            date: args.date,
            output_dir: args.output_dir,
            calendar: args.calendar_id,
        })
    }

    async fn run(&self) -> Result<()> {
        let start = Local
            .from_local_datetime(&self.date.and_time(NaiveTime::MIN))
            .single()
            .context("ambiguous start of day due to DST transition")?
            .with_timezone(&Utc);

        let end = Local
            .from_local_datetime(
                &self
                    .date
                    .and_time(NaiveTime::from_hms_opt(23, 59, 59).unwrap()),
            )
            .single()
            .context("ambiguous end of day due to DST transition")?
            .with_timezone(&Utc);

        let (_, events) = self
            .hub
            .events()
            .list(&self.calendar)
            .time_min(start)
            .time_max(end)
            .single_events(true)
            .order_by("startTime")
            .doit()
            .await
            .context("failed to fetch calendar events")?;

        for event in events.items.unwrap_or_default() {
            let title = event
                .summary
                .clone()
                .unwrap_or_else(|| "Untitled".to_string());

            let (start_time, date_str) = match &event.start {
                Some(dt) if dt.date_time.is_some() => {
                    let local = dt.date_time.unwrap().with_timezone(&Local);
                    (
                        Some(local.format("%H:%M").to_string()),
                        local.format("%Y-%m-%d").to_string(),
                    )
                }
                Some(dt) if dt.date.is_some() => (None, dt.date.unwrap().to_string()),
                _ => (None, self.date.to_string()),
            };

            let end_time = match &event.end {
                Some(dt) if dt.date_time.is_some() => {
                    let local = dt.date_time.unwrap().with_timezone(&Local);
                    Some(local.format("%H:%M").to_string())
                }
                _ => None,
            };

            let attendees = event
                .attendees
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|a| Attendee {
                    name: a.display_name.clone(),
                    email: a.email.clone(),
                })
                .collect();

            let data = EventData {
                title: title.clone(),
                date: date_str,
                start_time: start_time.clone(),
                end_time,
                description: event.description.clone(),
                location: event.location.clone(),
                attendees,
                link: event.html_link.clone(),
            };

            let rendered = self
                .hbs
                .render("meeting", &data)
                .with_context(|| format!("failed to render template for event: {}", title))?;

            let filename = match &start_time {
                Some(t) => format!("{}-{}.md", t.replace(':', "-"), sanitize_filename(&title)),
                None => format!("{}.md", sanitize_filename(&title)),
            };

            let output_path = self.output_dir.join(&filename);
            std::fs::write(&output_path, rendered)
                .with_context(|| format!("failed to write {}", output_path.display()))?;

            println!("Wrote {}", output_path.display());
        }

        Ok(())
    }
}

fn default_client_secret_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("~/.config"))
        .join(APPNAME)
        .join("client_secret.json")
}

fn token_cache_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("~/.local/share"))
        .join(APPNAME)
        .join("token.json")
}

fn sanitize_filename(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .to_lowercase()
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let app = App::new(args).await?;
    app.run().await
}
