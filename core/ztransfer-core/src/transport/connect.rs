// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Preserve the point of failure when several local addresses race. A
//! reachable server's identity error takes precedence over a stale NIC.
use super::{Channel, CoreError, Duration, Result, SocketAddr, TlsConnector};
use crate::discovery::{local_routes, LanRoute};
use rustls_pki_types::ServerName;
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use tokio::net::TcpStream;
use tokio::time::{timeout_at, Instant};

#[derive(Debug, Copy, Clone, PartialEq, Eq, Ord, PartialOrd)]
pub(crate) enum DialIssue {
    Unreachable,
    Timeout,
    Denied,
    Refused,
    Handshake,
    Identity,
}

impl DialIssue {
    fn tcp(kind: ErrorKind) -> Self {
        match kind {
            ErrorKind::TimedOut => Self::Timeout,
            ErrorKind::PermissionDenied => Self::Denied,
            ErrorKind::ConnectionRefused => Self::Refused,
            _ => Self::Unreachable,
        }
    }

    pub(crate) fn pairing_error(self) -> CoreError {
        // No remote address, user-controlled message, or QR credential.
        let text = match self {
            Self::Unreachable => "扫码无可用网络，请连接同一 Wi-Fi 或个人热点",
            Self::Timeout => "扫码连接超时，请尝试使用个人热点，切换网络后刷新二维码",
            Self::Denied => "扫码联网权限受限，请在系统设置中允许应用访问本地网络",
            Self::Refused => "扫码连接被拒绝，请打开对方的 ZTransfer 并重新生成二维码",
            Self::Handshake => "扫码加密握手中断，请保持两端应用打开并检查版本",
            Self::Identity => {
                return CoreError::Crypto("扫码身份验证未通过，请在原设备上重新生成二维码".into())
            }
        };
        CoreError::Transport(text.into())
    }
}

/// Diagnose a failed race only after *all* authorized endpoints have been
/// tried. Subnets never gate a connection: routed LANs and emulator NAT work.
#[derive(Default)]
pub(crate) struct DialFailures {
    best: Option<DialIssue>,
    mixed: bool,
}

impl DialFailures {
    pub(crate) fn record(&mut self, issue: DialIssue) {
        if let Some(best) = self.best {
            self.mixed |= best != issue;
            self.best = Some(best.max(issue));
        } else {
            self.best = Some(issue);
        }
    }

    pub(crate) fn explain(&self, addresses: &[String]) -> CoreError {
        self.diagnose(addresses, &local_routes())
    }

    fn diagnose(&self, addresses: &[String], routes: &[LanRoute]) -> CoreError {
        let issue = self.best.unwrap_or(DialIssue::Unreachable);
        // A positive handshake or local permission error carries specific
        // information. An unrelated refused virtual NIC must not mask a timeout.
        if matches!(
            issue,
            DialIssue::Identity | DialIssue::Handshake | DialIssue::Denied
        ) {
            return issue.pairing_error();
        }
        if different_subnets(addresses, routes) {
            return CoreError::Transport(
                "扫码网段可能不同，请让电脑连接手机热点，再重新生成二维码".into(),
            );
        }
        if self.mixed && issue == DialIssue::Refused {
            return CoreError::Transport(
                "扫码多个地址均未连通，请确认两端连接同一 Wi-Fi 或热点，再重新生成二维码".into(),
            );
        }
        issue.pairing_error()
    }
}

fn different_subnets(addresses: &[String], routes: &[LanRoute]) -> bool {
    let mut compared = false;
    for host in addresses {
        let Ok(ip) = host.parse::<Ipv4Addr>() else {
            return false;
        };
        if !ip.is_private() {
            return false;
        }
        for route in routes {
            match route.same_subnet(ip) {
                Some(true) => return false,
                Some(false) => compared = true,
                None => {}
            }
        }
    }
    compared
}

impl Channel {
    pub(crate) async fn connect(addr: SocketAddr, tls: &TlsConnector) -> Result<Self> {
        Self::dial(addr, tls).await.map_err(|(_, err)| err)
    }

    pub(crate) async fn dial(
        addr: SocketAddr,
        tls: &TlsConnector,
    ) -> std::result::Result<Self, (DialIssue, CoreError)> {
        let until = Instant::now() + Duration::from_secs(6);
        let tcp = timeout_at(until, TcpStream::connect(addr))
            .await
            .map_err(|_| (DialIssue::Timeout, CoreError::Transport("连接超时".into())))?
            .map_err(|e| {
                (
                    DialIssue::tcp(e.kind()),
                    CoreError::Transport(format!("无法连接，{e}")),
                )
            })?;
        let handshake = async {
            super::configure_stream(&tcp)?;
            let server_name = ServerName::try_from("ztransfer.local")
                .map_err(|e| CoreError::Crypto(e.to_string()))?;
            let stream = tls
                .connect(server_name, tcp)
                .await
                .map_err(|e| match e.kind() {
                    ErrorKind::InvalidData => CoreError::Crypto(format!("无法验证对端证书，{e}")),
                    _ => CoreError::Transport(format!("加密连接中断，{e}")),
                })?;
            Self::open(stream).await
        };
        timeout_at(until, handshake)
            .await
            .map_err(|_| {
                (
                    DialIssue::Handshake,
                    CoreError::Transport("加密握手超时".into()),
                )
            })?
            .map_err(|err| {
                let issue = if matches!(err, CoreError::Crypto(_)) {
                    DialIssue::Identity
                } else {
                    DialIssue::Handshake
                };
                (issue, err)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_addresses_do_not_blame_the_peer_or_hide_identity_errors() {
        let mut outcome = DialFailures::default();
        let routes = [LanRoute {
            ip: Ipv4Addr::new(192, 168, 12, 5),
            prefix: Some(24),
            preferred: true,
        }];
        let mut hosts = vec!["10.8.1.5".to_string(), "192.168.9.11".to_string()];
        outcome.record(DialIssue::Refused);
        assert!(outcome
            .diagnose(&hosts, &[])
            .to_string()
            .contains("扫码连接被拒绝"));
        outcome.record(DialIssue::Timeout);
        let error = outcome.diagnose(&hosts, &routes).to_string();
        assert!(error.contains("扫码网段可能不同"));
        assert!(!error.contains("10.8."));
        hosts.push("192.168.12.111".into());
        assert!(outcome
            .diagnose(&hosts, &routes)
            .to_string()
            .contains("多个地址"));
        hosts.pop();
        outcome.record(DialIssue::Handshake);
        assert!(outcome
            .diagnose(&hosts, &routes)
            .to_string()
            .contains("握手"));
        outcome.record(DialIssue::Identity);
        assert!(outcome
            .diagnose(&hosts, &routes)
            .to_string()
            .contains("身份"));
    }

    #[test]
    fn uncertain_networks_do_not_produce_a_false_subnet_claim() {
        let route = LanRoute {
            ip: Ipv4Addr::new(10, 0, 2, 12),
            prefix: Some(24),
            preferred: true,
        };
        let hosts = vec!["192.168.44.1".to_string()];
        assert!(!different_subnets(&[], &[route]));
        assert!(!different_subnets(&["127.0.0.1".into()], &[route]));
        assert!(!different_subnets(&["169.254.2.1".into()], &[route]));
        assert!(!different_subnets(&hosts, &[]));
        assert!(!different_subnets(
            &hosts,
            &[LanRoute {
                prefix: None,
                ..route
            }]
        ));
        let mut failure = DialFailures::default();
        failure.record(DialIssue::Denied);
        assert!(failure
            .diagnose(&hosts, &[route])
            .to_string()
            .contains("权限"));
    }

    #[test]
    fn qr_distinguishes_dial_stages_and_keeps_most_specific_failure() {
        assert_eq!(
            DialIssue::tcp(ErrorKind::PermissionDenied),
            DialIssue::Denied
        );
        assert_eq!(
            DialIssue::tcp(ErrorKind::ConnectionRefused),
            DialIssue::Refused
        );
        assert_eq!(
            DialIssue::tcp(ErrorKind::NetworkUnreachable),
            DialIssue::Unreachable
        );
        let timeout = DialIssue::tcp(ErrorKind::TimedOut);
        assert!(timeout.pairing_error().to_string().contains("热点"));
        assert_eq!(timeout.max(DialIssue::Identity), DialIssue::Identity);
        assert_eq!(DialIssue::Handshake.max(timeout), DialIssue::Handshake);
    }
}
