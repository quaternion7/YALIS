use std::io;

/// Cleanup always runs before this function. Keep the initiating failure first
/// and retain secondary failures instead of replacing the original diagnosis.
pub(crate) fn with_cleanup(
    primary: io::Result<()>,
    cleanups: impl IntoIterator<Item = (&'static str, io::Result<()>)>,
) -> io::Result<()> {
    let mut failure = primary.err();
    for (stage, cleanup) in cleanups {
        if let Err(error) = cleanup {
            failure = Some(match failure {
                Some(original) => io::Error::new(
                    original.kind(),
                    format!("{original}; {stage} cleanup failed: {error}"),
                ),
                None => io::Error::new(error.kind(), format!("{stage} cleanup failed: {error}")),
            });
        }
    }
    failure.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_does_not_replace_the_initiating_failure() {
        let error = with_cleanup(
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "capture failed")),
            [
                ("network", Err(io::Error::other("session read timeout"))),
                ("session", Err(io::Error::other("termination unconfirmed"))),
            ],
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(
            error.to_string(),
            "capture failed; network cleanup failed: session read timeout; session cleanup failed: termination unconfirmed"
        );
    }

    #[test]
    fn cleanup_failure_is_reported_after_a_successful_run() {
        let error = with_cleanup(
            Ok(()),
            [
                ("network", Ok(())),
                (
                    "session",
                    Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "termination expired",
                    )),
                ),
            ],
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            error.to_string(),
            "session cleanup failed: termination expired"
        );
        assert!(with_cleanup(Ok(()), [("network", Ok(()))]).is_ok());
    }
}
