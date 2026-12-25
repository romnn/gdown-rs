//! Answers the requests of the `gdown` binary with canned replies, without any network access.
//!
//! The binary uses the server as its proxy, so requests for every host arrive here.
//! HTTPS tunnels end at a self-signed certificate that `--no-check-certificate` accepts.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;

use color_eyre::eyre;
use indoc::formatdoc;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};

/// A request as the server would see it, with the URL in full.
pub struct Request {
    pub url: String,
    /// First byte asked for by an open-ended `Range` header.
    pub range_start: Option<usize>,
}

#[derive(Clone)]
pub struct Reply {
    status: u16,
    headers: Vec<String>,
    body: Vec<u8>,
}

impl Reply {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn html(body: &str) -> Self {
        Self::new(200, body).header("Content-Type: text/html; charset=utf-8")
    }

    /// Answers with a file the way Google Drive does.
    pub fn file(name: &str, body: impl Into<Vec<u8>>) -> Self {
        Self::new(200, body)
            .header("Content-Type: application/octet-stream")
            .header(&format!(
                r#"Content-Disposition: attachment; filename="{name}""#
            ))
    }

    /// Answers with the listing of a folder, whose entries are given by their links and names.
    pub fn folder(entries: &[(&str, &str)]) -> Self {
        let entries: String = entries
            .iter()
            .map(|(link, name)| {
                formatdoc! {r#"
                    <div class="flip-entry">
                      <a href="{link}"><div class="flip-entry-title">{name}</div></a>
                    </div>
                "#}
            })
            .collect();
        Self::html(&format!(
            r#"<title>shared</title><div class="flip-entries">{entries}</div>"#
        ))
    }

    pub fn header(mut self, line: &str) -> Self {
        self.headers.push(line.to_string());
        self
    }
}

pub struct FakeDrive {
    address: SocketAddr,
}

impl FakeDrive {
    /// Starts a server that lives as long as the test process.
    pub fn start(answer: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> eyre::Result<Self> {
        // The key is public like the rest of the tests and protects nothing.
        let certificate = CertificateDer::from(include_bytes!("certificate.der").as_slice());
        let key = PrivatePkcs8KeyDer::from(include_bytes!("key.der").as_slice());
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key.into())?;
        let server = Arc::new(Server {
            tls: Arc::new(tls),
            answer: Box::new(answer),
        });

        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let address = listener.local_addr()?;
        std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let server = Arc::clone(&server);
                // The client may hang up at any time, so a failed connection is no test failure.
                std::thread::spawn(move || server.serve(connection));
            }
        });
        Ok(Self { address })
    }

    /// Returns a `gdown` command that runs in `directory` and talks only to this server.
    pub fn gdown(&self, directory: &Path) -> assert_cmd::Command {
        let mut command = assert_cmd::cargo::cargo_bin_cmd!("gdown");
        command
            .current_dir(directory)
            .env_remove("RUST_LOG")
            .arg("--no-check-certificate")
            .arg(format!(
                "--proxy=http://user:proxy-password@{}",
                self.address
            ));
        command
    }
}

struct Server {
    tls: Arc<rustls::ServerConfig>,
    answer: Box<dyn Fn(&Request) -> Reply + Send + Sync>,
}

impl Server {
    fn serve(&self, connection: TcpStream) -> eyre::Result<()> {
        let mut connection = BufReader::new(connection);
        let request = read_request(&mut connection)?;

        let Some(host) = request.url.strip_suffix(":443") else {
            // A plain HTTP request names the full URL to a proxy.
            return self.reply(&request, connection.get_mut());
        };

        // Any other request is a `CONNECT` for a TLS tunnel.
        connection.get_mut().write_all(b"HTTP/1.1 200 OK\r\n\r\n")?;
        let session = rustls::ServerConnection::new(Arc::clone(&self.tls))?;
        let mut tunnel = BufReader::new(rustls::StreamOwned::new(session, connection.into_inner()));
        let mut request = read_request(&mut tunnel)?;
        request.url = format!("https://{host}{}", request.url);
        self.reply(&request, tunnel.get_mut())
    }

    fn reply(&self, request: &Request, connection: &mut impl Write) -> eyre::Result<()> {
        let Reply {
            status,
            headers,
            body,
        } = (self.answer)(request);
        write!(connection, "HTTP/1.1 {status} Canned\r\n")?;
        for header in headers {
            write!(connection, "{header}\r\n")?;
        }
        write!(connection, "Content-Length: {}\r\n", body.len())?;
        write!(connection, "Connection: close\r\n\r\n")?;
        connection.write_all(&body)?;
        connection.flush()?;
        Ok(())
    }
}

/// Reads the head of a request; no request that `gdown` sends has a body.
fn read_request(connection: &mut BufReader<impl Read>) -> eyre::Result<Request> {
    let mut line = String::new();
    connection.read_line(&mut line)?;
    let url = line
        .split(' ')
        .nth(1)
        .ok_or_else(|| eyre::eyre!("malformed request line: {line}"))?
        .to_string();

    let mut range_start = None;
    loop {
        line.clear();
        connection.read_line(&mut line)?;
        let header = line.trim_end().to_ascii_lowercase();
        if header.is_empty() {
            return Ok(Request { url, range_start });
        }
        if let Some(range) = header.strip_prefix("range: bytes=") {
            range_start = Some(range.trim_end_matches('-').parse()?);
        }
    }
}
