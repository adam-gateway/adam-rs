//! `adam-agent probe HOST:PORT`: whether something listens there. The startup probe of a sidecar on loopback, which a
//! kubelet cannot reach, in an image that has no shell to ask with.

use std::ffi::OsString;
use std::process::ExitCode;
use std::time::Duration;

/// How long the connection may take.
const LIMIT: Duration = Duration::from_secs(2);

/// The answer to `probe`, or `None` when `args` ask for something else. A wrong command line is 64.
pub async fn answer(args: &[OsString]) -> Option<ExitCode> {
    if args.first()?.to_str() != Some("probe") {
        return None;
    }
    let [_, address] = args else {
        eprintln!("adam-agent probe HOST:PORT");
        return Some(ExitCode::from(64));
    };
    Some(if listens(&address.to_string_lossy()).await {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

async fn listens(address: &str) -> bool {
    matches!(
        tokio::time::timeout(LIMIT, tokio::net::TcpStream::connect(address)).await,
        Ok(Ok(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn it_says_whether_something_listens() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        assert!(listens(&address).await);
        drop(listener);
        assert!(!listens(&address).await);
        assert!(!listens("no address").await);
    }

    #[tokio::test]
    async fn only_probe_is_answered() {
        assert!(answer(&["serve".into()]).await.is_none());
        assert!(answer(&[]).await.is_none());
        assert!(answer(&["probe".into()]).await.is_some());
    }
}
