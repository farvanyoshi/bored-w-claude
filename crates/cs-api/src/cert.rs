//! Why a site's certificate was refused, in words for the user. No engine
//! offers a way past such an error.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertProblem {
    Expired,
    NotYetValid,
    /// One of the two.
    OutOfDate,
    WrongName,
    UnknownIssuer,
    Revoked,
    Weak,
    Invalid,
}

impl CertProblem {
    /// From one of Chromium's network error codes.
    pub fn from_chromium(code: i32) -> Option<CertProblem> {
        Some(match code {
            -200 => CertProblem::WrongName,
            -201 => CertProblem::OutOfDate,
            -202 => CertProblem::UnknownIssuer,
            -206 => CertProblem::Revoked,
            -208 | -211 => CertProblem::Weak,
            -219..=-203 => CertProblem::Invalid,
            _ => return None,
        })
    }

    /// One line, for the status bar.
    pub fn summary(self) -> &'static str {
        match self {
            CertProblem::Expired => "its certificate has expired",
            CertProblem::NotYetValid => "its certificate is not valid yet",
            CertProblem::OutOfDate => "its certificate has expired, or is not valid yet",
            CertProblem::WrongName => "its certificate belongs to another site",
            CertProblem::UnknownIssuer => "nobody this computer trusts vouches for its certificate",
            CertProblem::Revoked => "its certificate was withdrawn",
            CertProblem::Weak => "its certificate is too weak to trust",
            CertProblem::Invalid => "its certificate is not valid",
        }
    }

    fn advice(self) -> &'static str {
        match self {
            CertProblem::Expired | CertProblem::NotYetValid | CertProblem::OutOfDate => {
                "If this computer's clock is wrong, set it right and try again. \
                 Otherwise only the site can fix this."
            }
            CertProblem::UnknownIssuer => {
                "If this is your own server, or your workplace's, add the \
                 certificate that signs for it to those this computer trusts."
            }
            _ => "Check the address for a typing mistake. Otherwise only the site can fix this.",
        }
    }

    /// The body of the page to show instead of the one at `host`, which is
    /// text already escaped for HTML.
    pub fn page(self, host: &str) -> String {
        format!(
            "<h1 style=\"font-size:1.5em\">This connection is not safe</h1>\
             <p>cellsurf did not open <b>{host}</b>: {}.</p>\
             <p>Someone may be posing as the site to read or change what you exchange with it. \
             Nothing you typed was sent.</p><p>{}</p>",
            self.summary(),
            self.advice()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromium_codes() {
        let of = CertProblem::from_chromium;
        assert_eq!(of(-201), Some(CertProblem::OutOfDate));
        assert_eq!(of(-202), Some(CertProblem::UnknownIssuer));
        assert_eq!(of(-207), Some(CertProblem::Invalid));
        assert_eq!(of(-105), None);
        assert_eq!(of(-199), None);
        assert_eq!(of(-220), None);
    }
}
