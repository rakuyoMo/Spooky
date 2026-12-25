//! 托管模块单元测试：本地 HTTP / HTTPS 替身、`HostingClient`、错误分类、隐私脱敏与认证流程。

use std::collections::VecDeque;
use std::future::Future;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::TcpListener;

use crate::foundation::diagnostics::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, DiagnosticsSink, SpookyTracingSubscriber,
};
use crate::runtime::CancelToken;

use super::auth::{DeviceFlowSleeper, GitHubDeviceFlow, GitLabPasswordGrant};
use super::client::{HostingClient, StaticTokenProvider, TokenProvider, now_epoch_secs};
use super::encoding::{
    build_api_url, encoded_segment, form_body, github_repository_path, gitlab_project_path,
    percent_decode_utf8,
};
use super::error::{HostingError, classify_status, message_in, next_page};
use super::http::{
    HttpRequest, HttpResponse, HttpTransport, ReqwestHttpTransport, is_loopback_url,
};
use super::runtime::HostingRuntime;
use super::types::{
    DeviceAuthorization, HostingAuthentication, HostingInstance, HostingIssue, HostingOwner,
    HostingRepository, HostingService, HostingUser, HostingVisibility, OAuthToken,
};

/// 固定有效测试 CA 根证书（DER，ECDSA P-256，SAN 含 `localhost` 与 `127.0.0.1`，2020–2099 有效）。
const TEST_CA_CERT_DER: &[u8] = &[
    0x30, 0x82, 0x01, 0x59, 0x30, 0x81, 0xff, 0xa0, 0x03, 0x02, 0x01, 0x02, 0x02, 0x14, 0x2b, 0xfb,
    0xec, 0xd0, 0x18, 0xcc, 0xb7, 0x78, 0x41, 0x82, 0x6f, 0x0a, 0xc7, 0x07, 0xf2, 0x1d, 0xf2, 0x5a,
    0xfe, 0xf6, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02, 0x30, 0x19,
    0x31, 0x17, 0x30, 0x15, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0c, 0x0e, 0x53, 0x70, 0x6f, 0x6f, 0x6b,
    0x79, 0x20, 0x54, 0x65, 0x73, 0x74, 0x20, 0x43, 0x41, 0x30, 0x20, 0x17, 0x0d, 0x32, 0x30, 0x30,
    0x31, 0x30, 0x31, 0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x5a, 0x18, 0x0f, 0x32, 0x30, 0x39, 0x39,
    0x31, 0x32, 0x33, 0x31, 0x32, 0x33, 0x35, 0x39, 0x35, 0x39, 0x5a, 0x30, 0x19, 0x31, 0x17, 0x30,
    0x15, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0c, 0x0e, 0x53, 0x70, 0x6f, 0x6f, 0x6b, 0x79, 0x20, 0x54,
    0x65, 0x73, 0x74, 0x20, 0x43, 0x41, 0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce,
    0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    0x04, 0x72, 0xa0, 0x68, 0xa8, 0x53, 0x2a, 0x97, 0x95, 0x92, 0xc7, 0x8d, 0x7e, 0x33, 0xd0, 0x41,
    0x39, 0x27, 0xdd, 0x32, 0x3e, 0xd4, 0x8c, 0x02, 0x48, 0x24, 0x2c, 0x8c, 0xd5, 0x00, 0x09, 0xc7,
    0x15, 0x9c, 0x2f, 0x21, 0x6d, 0x95, 0xe3, 0x9c, 0xde, 0x4c, 0x96, 0x2b, 0xaa, 0x8b, 0x79, 0x80,
    0xfc, 0x14, 0x13, 0x9a, 0x41, 0x14, 0x39, 0xef, 0x22, 0x33, 0xd0, 0xd1, 0x79, 0xcd, 0xca, 0x30,
    0x53, 0xa3, 0x23, 0x30, 0x21, 0x30, 0x0f, 0x06, 0x03, 0x55, 0x1d, 0x13, 0x01, 0x01, 0xff, 0x04,
    0x05, 0x30, 0x03, 0x01, 0x01, 0xff, 0x30, 0x0e, 0x06, 0x03, 0x55, 0x1d, 0x0f, 0x01, 0x01, 0xff,
    0x04, 0x04, 0x03, 0x02, 0x01, 0x06, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04,
    0x03, 0x02, 0x03, 0x49, 0x00, 0x30, 0x46, 0x02, 0x21, 0x00, 0xf3, 0xad, 0x2c, 0x6d, 0xc9, 0xac,
    0x7b, 0x42, 0x09, 0xed, 0x19, 0xc0, 0x9a, 0x65, 0x6f, 0x97, 0x80, 0xf5, 0xf1, 0xbd, 0xbf, 0x03,
    0xd2, 0x47, 0xf8, 0xee, 0x9b, 0x30, 0xf2, 0x0a, 0xd1, 0xc3, 0x02, 0x21, 0x00, 0xbe, 0x53, 0x02,
    0x78, 0xb9, 0xb8, 0xed, 0x18, 0x94, 0xca, 0x85, 0x68, 0xa6, 0x3e, 0xa2, 0xee, 0x67, 0xaf, 0xe3,
    0xb4, 0xab, 0xe6, 0x25, 0xbd, 0x94, 0x16, 0xe3, 0x8d, 0xe8, 0x9e, 0xec, 0x39,
];

/// 由测试 CA 签发的服务端证书（DER）。
const TEST_SERVER_CERT_DER: &[u8] = &[
    0x30, 0x82, 0x01, 0x7f, 0x30, 0x82, 0x01, 0x25, 0xa0, 0x03, 0x02, 0x01, 0x02, 0x02, 0x14, 0x6a,
    0x82, 0x96, 0xcc, 0x8d, 0x5b, 0x5d, 0x2f, 0xc8, 0x72, 0x11, 0x47, 0x77, 0xcd, 0xf7, 0xf4, 0x74,
    0x4c, 0xcf, 0x43, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02, 0x30,
    0x19, 0x31, 0x17, 0x30, 0x15, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0c, 0x0e, 0x53, 0x70, 0x6f, 0x6f,
    0x6b, 0x79, 0x20, 0x54, 0x65, 0x73, 0x74, 0x20, 0x43, 0x41, 0x30, 0x20, 0x17, 0x0d, 0x32, 0x30,
    0x30, 0x31, 0x30, 0x31, 0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x5a, 0x18, 0x0f, 0x32, 0x30, 0x39,
    0x39, 0x31, 0x32, 0x33, 0x31, 0x32, 0x33, 0x35, 0x39, 0x35, 0x39, 0x5a, 0x30, 0x14, 0x31, 0x12,
    0x30, 0x10, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0c, 0x09, 0x31, 0x32, 0x37, 0x2e, 0x30, 0x2e, 0x30,
    0x2e, 0x31, 0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
    0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04, 0xee, 0xda, 0x0b,
    0xe1, 0x4f, 0xb4, 0xba, 0xee, 0x1a, 0x41, 0x97, 0xb6, 0xe1, 0x45, 0x07, 0xa0, 0x21, 0x29, 0xaa,
    0x3b, 0x20, 0xe1, 0x18, 0x18, 0x74, 0x53, 0x91, 0x1e, 0x40, 0x16, 0x82, 0xd0, 0x4d, 0x20, 0x08,
    0x8a, 0x73, 0xdf, 0x3b, 0x88, 0xd8, 0x1d, 0x69, 0xe6, 0x24, 0xed, 0xb2, 0x84, 0x4f, 0x32, 0x6d,
    0x10, 0x7a, 0x07, 0xbb, 0xef, 0x64, 0xab, 0xc6, 0xd2, 0x17, 0x0c, 0xef, 0x5c, 0xa3, 0x4e, 0x30,
    0x4c, 0x30, 0x09, 0x06, 0x03, 0x55, 0x1d, 0x13, 0x04, 0x02, 0x30, 0x00, 0x30, 0x0e, 0x06, 0x03,
    0x55, 0x1d, 0x0f, 0x01, 0x01, 0xff, 0x04, 0x04, 0x03, 0x02, 0x05, 0xa0, 0x30, 0x13, 0x06, 0x03,
    0x55, 0x1d, 0x25, 0x04, 0x0c, 0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03,
    0x01, 0x30, 0x1a, 0x06, 0x03, 0x55, 0x1d, 0x11, 0x04, 0x13, 0x30, 0x11, 0x82, 0x09, 0x6c, 0x6f,
    0x63, 0x61, 0x6c, 0x68, 0x6f, 0x73, 0x74, 0x87, 0x04, 0x7f, 0x00, 0x00, 0x01, 0x30, 0x0a, 0x06,
    0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02, 0x03, 0x48, 0x00, 0x30, 0x45, 0x02, 0x20,
    0x27, 0x82, 0x58, 0xe8, 0x01, 0xd7, 0x2d, 0x5d, 0xfa, 0x1d, 0xd0, 0xde, 0x56, 0x72, 0x84, 0xf8,
    0x24, 0x12, 0x2d, 0x3c, 0x08, 0xa5, 0xeb, 0xc4, 0x8f, 0x16, 0xdb, 0xe8, 0xb7, 0xbe, 0x5f, 0x39,
    0x02, 0x21, 0x00, 0xca, 0xfa, 0x10, 0x5b, 0x7c, 0x70, 0x5c, 0x70, 0xf1, 0x96, 0x0c, 0x20, 0xdf,
    0xd4, 0x78, 0x54, 0x85, 0x94, 0x15, 0x3f, 0x6e, 0x01, 0xa9, 0xf1, 0x30, 0x95, 0x76, 0x0a, 0xe8,
    0xa3, 0x6e, 0x01,
];

/// 测试服务端私钥（PKCS#8 DER）。
const TEST_SERVER_KEY_DER: &[u8] = &[
    0x30, 0x81, 0x87, 0x02, 0x01, 0x00, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02,
    0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x04, 0x6d, 0x30, 0x6b, 0x02,
    0x01, 0x01, 0x04, 0x20, 0x6e, 0xd9, 0x1d, 0x1f, 0xe1, 0xd6, 0x9e, 0xab, 0x7c, 0x61, 0x0a, 0x73,
    0x93, 0x55, 0xe9, 0xb4, 0x24, 0x1d, 0x2d, 0x96, 0x58, 0x91, 0xd1, 0xc1, 0x2c, 0x91, 0x0c, 0x9c,
    0xd3, 0x8a, 0x82, 0x12, 0xa1, 0x44, 0x03, 0x42, 0x00, 0x04, 0xee, 0xda, 0x0b, 0xe1, 0x4f, 0xb4,
    0xba, 0xee, 0x1a, 0x41, 0x97, 0xb6, 0xe1, 0x45, 0x07, 0xa0, 0x21, 0x29, 0xaa, 0x3b, 0x20, 0xe1,
    0x18, 0x18, 0x74, 0x53, 0x91, 0x1e, 0x40, 0x16, 0x82, 0xd0, 0x4d, 0x20, 0x08, 0x8a, 0x73, 0xdf,
    0x3b, 0x88, 0xd8, 0x1d, 0x69, 0xe6, 0x24, 0xed, 0xb2, 0x84, 0x4f, 0x32, 0x6d, 0x10, 0x7a, 0x07,
    0xbb, 0xef, 0x64, 0xab, 0xc6, 0xd2, 0x17, 0x0c, 0xef, 0x5c,
];

/// 未被任何 CA 信任的自签名证书（DER）。
const TEST_UNTRUSTED_CERT_DER: &[u8] = &[
    0x30, 0x82, 0x01, 0x7a, 0x30, 0x82, 0x01, 0x20, 0xa0, 0x03, 0x02, 0x01, 0x02, 0x02, 0x14, 0x05,
    0x04, 0x96, 0x41, 0x07, 0x45, 0xb1, 0x26, 0x1d, 0x8f, 0xd7, 0xba, 0x04, 0x86, 0x95, 0x69, 0x62,
    0xf9, 0xbb, 0x29, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02, 0x30,
    0x14, 0x31, 0x12, 0x30, 0x10, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0c, 0x09, 0x31, 0x32, 0x37, 0x2e,
    0x30, 0x2e, 0x30, 0x2e, 0x31, 0x30, 0x20, 0x17, 0x0d, 0x32, 0x30, 0x30, 0x31, 0x30, 0x31, 0x30,
    0x30, 0x30, 0x30, 0x30, 0x30, 0x5a, 0x18, 0x0f, 0x32, 0x30, 0x39, 0x39, 0x31, 0x32, 0x33, 0x31,
    0x32, 0x33, 0x35, 0x39, 0x35, 0x39, 0x5a, 0x30, 0x14, 0x31, 0x12, 0x30, 0x10, 0x06, 0x03, 0x55,
    0x04, 0x03, 0x0c, 0x09, 0x31, 0x32, 0x37, 0x2e, 0x30, 0x2e, 0x30, 0x2e, 0x31, 0x30, 0x59, 0x30,
    0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce,
    0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04, 0xc3, 0xa7, 0xe7, 0x51, 0x33, 0xcc, 0xf1, 0xe5,
    0xc7, 0x51, 0x07, 0xf6, 0x14, 0x3c, 0xa8, 0x65, 0x6c, 0x8b, 0x2d, 0xfb, 0x00, 0x8b, 0x10, 0x8b,
    0x7f, 0x2f, 0x86, 0x0a, 0x22, 0x8b, 0x95, 0xe3, 0xe3, 0x44, 0x60, 0x18, 0xd3, 0xf5, 0x8d, 0xb9,
    0x50, 0xa6, 0x00, 0x7e, 0x65, 0x59, 0xdd, 0xc8, 0xdc, 0x3a, 0xdd, 0xa9, 0xce, 0xa5, 0x23, 0xfe,
    0xc7, 0xfb, 0xd0, 0x8a, 0xbe, 0x3f, 0x06, 0x0b, 0xa3, 0x4e, 0x30, 0x4c, 0x30, 0x09, 0x06, 0x03,
    0x55, 0x1d, 0x13, 0x04, 0x02, 0x30, 0x00, 0x30, 0x0e, 0x06, 0x03, 0x55, 0x1d, 0x0f, 0x01, 0x01,
    0xff, 0x04, 0x04, 0x03, 0x02, 0x05, 0xa0, 0x30, 0x13, 0x06, 0x03, 0x55, 0x1d, 0x25, 0x04, 0x0c,
    0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01, 0x30, 0x1a, 0x06, 0x03,
    0x55, 0x1d, 0x11, 0x04, 0x13, 0x30, 0x11, 0x82, 0x09, 0x6c, 0x6f, 0x63, 0x61, 0x6c, 0x68, 0x6f,
    0x73, 0x74, 0x87, 0x04, 0x7f, 0x00, 0x00, 0x01, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce,
    0x3d, 0x04, 0x03, 0x02, 0x03, 0x48, 0x00, 0x30, 0x45, 0x02, 0x20, 0x49, 0x8b, 0xcd, 0x06, 0xc7,
    0xec, 0x3e, 0xea, 0xca, 0x98, 0x42, 0x7f, 0x7b, 0x0f, 0x58, 0xcb, 0x46, 0xbd, 0xd2, 0x50, 0x51,
    0xbf, 0x30, 0x8e, 0xbc, 0x3b, 0x51, 0x04, 0x6d, 0x8b, 0x16, 0x95, 0x02, 0x21, 0x00, 0x8b, 0xea,
    0x1d, 0x91, 0x96, 0xb6, 0x4f, 0x4f, 0x58, 0x1e, 0x12, 0x90, 0x44, 0xf4, 0x77, 0x3a, 0x51, 0x71,
    0x2b, 0x04, 0xaf, 0x7b, 0x1f, 0xa2, 0x14, 0x62, 0x43, 0x12, 0xdb, 0x09, 0x0a, 0x0f,
];

/// 未受信任自签名证书私钥（PKCS#8 DER）。
const TEST_UNTRUSTED_KEY_DER: &[u8] = &[
    0x30, 0x81, 0x87, 0x02, 0x01, 0x00, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02,
    0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x04, 0x6d, 0x30, 0x6b, 0x02,
    0x01, 0x01, 0x04, 0x20, 0xe6, 0x18, 0x70, 0x2f, 0xf8, 0x7d, 0xd4, 0x0c, 0xe1, 0x04, 0x39, 0x8f,
    0xba, 0x51, 0xb4, 0x61, 0x59, 0x37, 0xe3, 0xa5, 0xb7, 0x14, 0xb3, 0xd7, 0x6d, 0xd2, 0x2f, 0xfa,
    0xbc, 0xf4, 0xfa, 0xaf, 0xa1, 0x44, 0x03, 0x42, 0x00, 0x04, 0xc3, 0xa7, 0xe7, 0x51, 0x33, 0xcc,
    0xf1, 0xe5, 0xc7, 0x51, 0x07, 0xf6, 0x14, 0x3c, 0xa8, 0x65, 0x6c, 0x8b, 0x2d, 0xfb, 0x00, 0x8b,
    0x10, 0x8b, 0x7f, 0x2f, 0x86, 0x0a, 0x22, 0x8b, 0x95, 0xe3, 0xe3, 0x44, 0x60, 0x18, 0xd3, 0xf5,
    0x8d, 0xb9, 0x50, 0xa6, 0x00, 0x7e, 0x65, 0x59, 0xdd, 0xc8, 0xdc, 0x3a, 0xdd, 0xa9, 0xce, 0xa5,
    0x23, 0xfe, 0xc7, 0xfb, 0xd0, 0x8a, 0xbe, 0x3f, 0x06, 0x0b,
];

/// 本地替身服务器捕获到的单个 HTTP 请求快照。
#[derive(Clone, Debug)]
struct CapturedRequest {
    /// HTTP 方法名。
    method: String,

    /// 请求目标路径与查询串。
    target: String,

    /// 小写化后的请求头列表。
    headers: Vec<(String, String)>,

    /// 请求体字节。
    body: Vec<u8>,
}

impl CapturedRequest {
    /// 按大小写不敏感查找请求头。
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// 本地 HTTP/1.1 替身返回的响应结构。
#[derive(Clone, Debug)]
struct StubHttpReply {
    /// HTTP 状态码。
    status: u16,

    /// 响应头集合。
    headers: Vec<(String, String)>,

    /// 响应体字节。
    body: Vec<u8>,
}

impl StubHttpReply {
    /// 构造简单状态码与字节体的响应。
    fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    /// 附加单个响应头。
    fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

/// 绑定到 `127.0.0.1:0` 的本地异步 HTTP / HTTPS 替身服务器，结束测试时自动停止接受连接。
struct LocalStubServer {
    /// 监听地址。
    addr: SocketAddr,

    /// 停止接收新连接的异步通知。
    shutdown: CancelToken,
}

impl LocalStubServer {
    /// 启动本地明文 HTTP 替身服务器，每个连接先于等待前完成端口绑定。
    async fn start_http<F, Fut>(handler: F) -> Self
    where
        F: Fn(CapturedRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = StubHttpReply> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local http listener");
        let addr = listener.local_addr().expect("local addr");
        let shutdown = CancelToken::new();
        let shutdown_rx = shutdown.clone();
        let handler = Arc::new(handler);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = shutdown_rx.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else {
                            break;
                        };

                        let conn_handler = Arc::clone(&handler);

                        tokio::task::spawn_blocking(move || {
                            let Ok(mut std_stream) = stream.into_std() else {
                                return;
                            };

                            let _ = std_stream.set_nonblocking(false);
                            let _ = std_stream.set_read_timeout(Some(Duration::from_secs(30)));
                            let _ = std_stream.set_write_timeout(Some(Duration::from_secs(30)));
                            serve_http1_connection(&mut std_stream, conn_handler);
                        });
                    }
                }
            }
        });

        Self { addr, shutdown }
    }

    /// 启动本地基于 `rustls::ServerConnection` 的 HTTPS 替身服务器。
    async fn start_https<F, Fut>(
        cert_der: &'static [u8],
        key_der: &'static [u8],
        handler: F,
    ) -> Self
    where
        F: Fn(CapturedRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = StubHttpReply> + Send + 'static,
    {
        let provider = Arc::new(rustls_graviola::default_provider());
        let cert = CertificateDer::from(cert_der);
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));

        let mut server_config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("safe TLS versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .expect("valid test server cert and key");

        // 仅协商 http/1.1，以验证客户端在 ALPN 中携带了协议列表且能回落到 HTTP/1.1。
        server_config.alpn_protocols = vec![b"http/1.1".to_vec()];

        let server_config = Arc::new(server_config);
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local https listener");
        let addr = listener.local_addr().expect("local addr");
        let shutdown = CancelToken::new();
        let shutdown_rx = shutdown.clone();
        let handler = Arc::new(handler);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = shutdown_rx.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else {
                            break;
                        };

                        let cfg = Arc::clone(&server_config);
                        let conn_handler = Arc::clone(&handler);

                        tokio::task::spawn_blocking(move || {
                            let Ok(std_stream) = stream.into_std() else {
                                return;
                            };

                            let _ = std_stream.set_nonblocking(false);
                            let _ = std_stream.set_read_timeout(Some(Duration::from_secs(30)));
                            let _ = std_stream.set_write_timeout(Some(Duration::from_secs(30)));

                            let Ok(server_conn) = rustls::ServerConnection::new(cfg) else {
                                return;
                            };

                            let mut tls_stream = rustls::StreamOwned::new(server_conn, std_stream);
                            serve_http1_connection(&mut tls_stream, conn_handler);
                        });
                    }
                }
            }
        });

        Self { addr, shutdown }
    }

    /// 返回指定路径的 `http://127.0.0.1:<port><path>` 地址。
    fn http_url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// 返回指定路径的 `https://127.0.0.1:<port><path>` 地址。
    fn https_url(&self, path: &str) -> String {
        format!("https://{}{path}", self.addr)
    }
}

impl Drop for LocalStubServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// 在阻塞流上按 HTTP/1.1 解析单条请求并写出响应（关闭连接避免测试尾部空闲保持）。
fn serve_http1_connection<S, F, Fut>(stream: &mut S, handler: Arc<F>)
where
    S: Read + Write,
    F: Fn(CapturedRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = StubHttpReply> + Send + 'static,
{
    let Some(request) = read_http1_request(stream) else {
        return;
    };

    let reply = tokio::runtime::Handle::current().block_on(handler(request));

    let reason = match reply.status {
        200 => "OK",
        201 => "Created",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        502 => "Bad Gateway",
        _ => "Status",
    };

    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        reply.status,
        reply.body.len()
    );

    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }

    head.push_str("\r\n");

    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }

    if stream.write_all(&reply.body).is_err() {
        return;
    }

    let _ = stream.flush();
}

/// 从同步字节流读取 HTTP/1.1 请求行、头部与固定长度请求体。
fn read_http1_request<S: Read>(stream: &mut S) -> Option<CapturedRequest> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();

    if reader.read_line(&mut request_line).ok()? == 0 {
        return None;
    }

    let mut parts = request_line
        .trim_end_matches(['\r', '\n'])
        .split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();

    let mut headers = Vec::new();
    let mut content_length = 0usize;

    loop {
        let mut line = String::new();

        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }

        let trimmed = line.trim_end_matches(['\r', '\n']);

        if trimmed.is_empty() {
            break;
        }

        if let Some((name, value)) = trimmed.split_once(':') {
            let lower = name.trim().to_ascii_lowercase();
            let val = value.trim().to_owned();

            if lower == "content-length" {
                content_length = val.parse::<usize>().unwrap_or(0);
            }

            headers.push((lower, val));
        }
    }

    let mut body = vec![0u8; content_length];

    if content_length > 0 {
        reader.read_exact(&mut body).ok()?;
    }

    Some(CapturedRequest {
        method,
        target,
        headers,
        body,
    })
}

/// 记忆型 `HttpTransport` 替身：按预设响应队列或回调记录全部发出的请求，无任何网络与时序抖动。
type MockHandler = Box<dyn Fn(&HttpRequest) -> Result<HttpResponse, HostingError> + Send + Sync>;

/// 内存 HTTP 传输替身，用于托管协议层与认证流程的确定性测试。
pub(super) struct MockHttpTransport {
    /// 已发出的请求列表。
    requests: Mutex<Vec<HttpRequest>>,

    /// 顺序弹出或复用的响应回调队列。
    handlers: Mutex<VecDeque<MockHandler>>,
}

impl MockHttpTransport {
    /// 使用固定处理闭包构造替身。
    pub(super) fn with_handler<F>(handler: F) -> Arc<Self>
    where
        F: Fn(&HttpRequest) -> Result<HttpResponse, HostingError> + Send + Sync + 'static,
    {
        let mut handlers: VecDeque<MockHandler> = VecDeque::new();
        handlers.push_back(Box::new(handler));

        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            handlers: Mutex::new(handlers),
        })
    }

    /// 使用按次消费的响应序列构造替身（最后一项在队列仅剩一项时不会自动弹出，或按需排队）。
    pub(super) fn with_sequence(items: Vec<Result<HttpResponse, HostingError>>) -> Arc<Self> {
        let mut handlers: VecDeque<MockHandler> = VecDeque::new();

        for item in items {
            handlers.push_back(Box::new(move |_| item.clone()));
        }

        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            handlers: Mutex::new(handlers),
        })
    }

    /// 替换当前响应处理器并清空历史请求。
    pub(super) fn reset<F>(&self, handler: F)
    where
        F: Fn(&HttpRequest) -> Result<HttpResponse, HostingError> + Send + Sync + 'static,
    {
        self.requests.lock().expect("lock requests").clear();
        let mut guard = self.handlers.lock().expect("lock handlers");
        guard.clear();
        guard.push_back(Box::new(handler));
    }

    /// 替换当前按次序返回的响应队列并清空历史请求。
    pub(super) fn reset_sequence(&self, items: Vec<Result<HttpResponse, HostingError>>) {
        self.requests.lock().expect("lock requests").clear();
        let mut guard = self.handlers.lock().expect("lock handlers");
        guard.clear();

        for item in items {
            guard.push_back(Box::new(move |_| item.clone()));
        }
    }

    /// 获取已发出请求的快照。
    pub(super) fn sent_requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().expect("lock requests").clone()
    }

    /// 返回已发出请求的数量。
    pub(super) fn request_count(&self) -> usize {
        self.requests.lock().expect("lock requests").len()
    }
}

impl HttpTransport for MockHttpTransport {
    fn send(
        &self,
        request: HttpRequest,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, HostingError>> + Send + '_>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            self.requests
                .lock()
                .expect("lock requests")
                .push(request.clone());

            let mut guard = self.handlers.lock().expect("lock handlers");

            if guard.len() > 1 {
                let handler = guard.pop_front().expect("non-empty handlers");
                handler(&request)
            } else if let Some(handler) = guard.front() {
                handler(&request)
            } else {
                Err(HostingError::Incompatible("no mock response".to_owned()))
            }
        })
    }
}

/// 确定性 `DeviceFlowSleeper` 替身：记录每次等待时长并支持可选回调或立即返回。
#[derive(Default)]
struct FakeSleeper {
    /// 记录到的历次等待时长。
    durations: Mutex<Vec<Duration>>,

    /// 若设置为 `Some(n)`，则在第 `n` 次调用等待时触发取消令牌。
    cancel_on_call: Mutex<Option<usize>>,
}

impl FakeSleeper {
    /// 取出已记录的等待时长列表。
    fn recorded(&self) -> Vec<Duration> {
        self.durations.lock().expect("lock durations").clone()
    }
}

impl DeviceFlowSleeper for FakeSleeper {
    fn sleep(
        &self,
        duration: Duration,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), HostingError>> + Send + '_>> {
        Box::pin(async move {
            let call_index = {
                let mut guard = self.durations.lock().expect("lock durations");
                guard.push(duration);
                guard.len()
            };

            if *self.cancel_on_call.lock().expect("lock cancel_on_call") == Some(call_index) {
                cancel.cancel();
            }

            if cancel.is_cancelled() {
                return Err(HostingError::Cancelled);
            }

            Ok(())
        })
    }
}

/// 单条捕获到的诊断日志快照。
#[derive(Clone)]
struct RecordedDiagnostic {
    /// 日志类别。
    category: String,

    /// 日志级别。
    level: DiagnosticLevel,

    /// 日志正文。
    message: String,

    /// 字段集合。
    fields: Vec<DiagnosticEntry>,
}

/// 测试用内存诊断日志接收端，捕获每条结构化诊断事件用于安全与隐私校验。
#[derive(Default)]
struct MemoryDiagnosticsSink {
    /// 已捕获的日志条目。
    entries: Mutex<Vec<RecordedDiagnostic>>,
}

impl MemoryDiagnosticsSink {
    /// 返回已记录日志的克隆快照。
    fn snapshot(&self) -> Vec<RecordedDiagnostic> {
        self.entries.lock().expect("lock diagnostics").clone()
    }
}

impl DiagnosticsSink for MemoryDiagnosticsSink {
    fn log(
        &self,
        category: &str,
        level: DiagnosticLevel,
        message: &str,
        fields: &[DiagnosticEntry],
    ) {
        self.entries
            .lock()
            .expect("lock diagnostics")
            .push(RecordedDiagnostic {
                category: category.to_owned(),
                level,
                message: message.to_owned(),
                fields: fields.to_vec(),
            });
    }
}

/// 构造 JSON 响应的测试辅助方法。
pub(super) fn json_response(status: u16, headers: Vec<(&str, &str)>, json: &str) -> HttpResponse {
    HttpResponse::new(
        status,
        headers
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        json.as_bytes().to_vec(),
    )
}

#[test]
fn types_and_encoding_match_swift_semantics() {
    assert!(!HostingService::GitHub.supports_comment_replies());
    assert!(HostingService::GitLab.supports_comment_replies());

    let github = HostingInstance::github();
    assert_eq!(github.api_url(), "https://api.github.com");
    assert_eq!(github.display_name(), "github.com");

    let gitlab_com = HostingInstance::gitlab_com();
    assert_eq!(gitlab_com.api_url(), "https://gitlab.com/api/v4");
    assert_eq!(gitlab_com.display_name(), "gitlab.com");

    let self_managed = HostingInstance {
        service: HostingService::GitLab,
        web_url: "https://git.example.com:8443/gitlab/".to_owned(),
    };
    assert_eq!(
        self_managed.api_url(),
        "https://git.example.com:8443/gitlab/api/v4"
    );
    assert_eq!(self_managed.display_name(), "git.example.com:8443/gitlab");

    assert_eq!(HostingVisibility::Private.as_str(), "private");
    assert_eq!(HostingVisibility::Internal.as_str(), "internal");
    assert_eq!(HostingVisibility::Public.as_str(), "public");

    // 路径段与表单编码：仅 A-Za-z0-9-._~ 保留，中文与特殊字符按 UTF-8 转大写十六进制。
    assert_eq!(encoded_segment("a-Z_0.9~"), "a-Z_0.9~");
    assert_eq!(
        encoded_segment("group/sub+1/项目"),
        "group%2Fsub%2B1%2F%E9%A1%B9%E7%9B%AE"
    );

    let form = String::from_utf8(form_body(&[
        ("username", "rakuyo"),
        ("password", "p@ss word+1"),
        ("grant_type", "password"),
    ]))
    .expect("utf8 form");
    assert_eq!(
        form,
        "grant_type=password&password=p%40ss%20word%2B1&username=rakuyo"
    );

    assert_eq!(
        github_repository_path("/owner//repo name/"),
        "repos/owner/repo%20name"
    );
    assert_eq!(
        gitlab_project_path("group/sub/project"),
        "projects/group%2Fsub%2Fproject"
    );

    // `build_api_url` 保留 `%2F` 不二次转义，同时将查询值中的 `+` 编码为 `%2B`。
    let api_url = build_api_url(
        &self_managed,
        "projects/group%2Fsub%2Frepo/merge_requests",
        &[("search".to_owned(), "a+b c".to_owned())],
    )
    .expect("build api url");
    assert_eq!(
        api_url,
        "https://git.example.com:8443/gitlab/api/v4/projects/group%2Fsub%2Frepo/merge_requests?search=a%2Bb%20c"
    );

    assert_eq!(
        percent_decode_utf8("group%2F%E9%A1%B9%E7%9B%AE+1").as_deref(),
        Some("group/项目+1")
    );
    assert_eq!(percent_decode_utf8("bad%2"), None);
    assert_eq!(percent_decode_utf8("bad%ZZ"), None);
    assert_eq!(percent_decode_utf8("%FF%FE"), None);
}

#[test]
fn reqwest_transport_http_redirects_gzip_cancel_and_unreachable() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    runtime.block_on(async {
        let recorded = Arc::new(Mutex::new(Vec::<CapturedRequest>::new()));
        let recorded_clone = Arc::clone(&recorded);
        let hang_started = CancelToken::new();
        let hang_release = CancelToken::new();
        let hang_started_srv = hang_started.clone();
        let hang_release_srv = hang_release.clone();

        let server = LocalStubServer::start_http(move |req| {
            let recorded = Arc::clone(&recorded_clone);
            let hang_started = hang_started_srv.clone();
            let hang_release = hang_release_srv.clone();

            async move {
                recorded.lock().expect("lock recorded").push(req.clone());

                match req.target.as_str() {
                    "/echo" => StubHttpReply::new(201, b"echo-ok".to_vec())
                        .with_header("X-Custom-Reply", "yes"),

                    "/gzip" => {
                        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
                        encoder
                            .write_all(br#"{"compressed":"hello-spooky"}"#)
                            .expect("write gzip");
                        let compressed = encoder.finish().expect("finish gzip");

                        StubHttpReply::new(200, compressed).with_header("Content-Encoding", "gzip")
                    }

                    "/redirect" => StubHttpReply::new(302, Vec::new())
                        .with_header("Location", "/redirect-target"),

                    "/redirect-target" => StubHttpReply::new(200, b"landed".to_vec()),

                    "/hang" => {
                        hang_started.cancel();
                        hang_release.cancelled().await;
                        StubHttpReply::new(200, b"late".to_vec())
                    }

                    _ => StubHttpReply::new(404, b"missing".to_vec()),
                }
            }
        })
        .await;

        let _default_transport = ReqwestHttpTransport::new().expect("default reqwest transport");
        let transport = ReqwestHttpTransport::new_no_proxy().expect("no-proxy loopback transport");

        // 1. 方法、请求头（含大小写替换）与请求体透传。
        let mut req = HttpRequest::new(server.http_url("/echo"), true);
        req.method = "POST".to_owned();
        req.set_header("X-Test", "old");
        req.set_header("x-test", "new");
        req.set_header("User-Agent", "SpookyTest");
        req.body = Some(b"payload-bytes".to_vec());

        let resp = transport
            .send(req, CancelToken::new())
            .await
            .expect("echo response");
        assert_eq!(resp.status_code, 201);
        assert_eq!(resp.body, b"echo-ok");
        assert_eq!(resp.header("x-custom-reply"), Some("yes"));

        let first = recorded.lock().expect("lock").remove(0);
        assert_eq!(first.method, "POST");
        assert_eq!(first.header("x-test"), Some("new"));
        assert_eq!(first.header("user-agent"), Some("SpookyTest"));
        assert_eq!(first.body, b"payload-bytes");

        // 2. gzip 自动解压。
        let gzip_resp = transport
            .send(
                HttpRequest::new(server.http_url("/gzip"), true),
                CancelToken::new(),
            )
            .await
            .expect("gzip response");
        assert_eq!(gzip_resp.status_code, 200);
        assert_eq!(gzip_resp.body, br#"{"compressed":"hello-spooky"}"#);

        // 3. `follows_redirects = false` 原样返回 302；`true` 自动跟随到目标。
        let mut no_follow = HttpRequest::new(server.http_url("/redirect"), true);
        no_follow.follows_redirects = false;

        let redirect_resp = transport
            .send(no_follow, CancelToken::new())
            .await
            .expect("no redirect response");
        assert_eq!(redirect_resp.status_code, 302);
        assert_eq!(redirect_resp.header("Location"), Some("/redirect-target"));

        let follow_resp = transport
            .send(
                HttpRequest::new(server.http_url("/redirect"), true),
                CancelToken::new(),
            )
            .await
            .expect("follow redirect response");
        assert_eq!(follow_resp.status_code, 200);
        assert_eq!(follow_resp.body, b"landed");

        // 4. 在请求挂起途中触发取消，不依赖延时，通过 CancelToken 精确同步。
        let cancel = CancelToken::new();
        let cancel_clone = cancel.clone();
        let transport = Arc::new(transport);
        let transport_clone = Arc::clone(&transport);
        let hang_url = server.http_url("/hang");

        let send_task = tokio::spawn(async move {
            transport_clone
                .send(HttpRequest::new(hang_url, true), cancel_clone)
                .await
        });

        hang_started.cancelled().await;
        cancel.cancel();

        let cancelled_result = send_task.await.expect("join cancelled send");
        assert_eq!(cancelled_result, Err(HostingError::Cancelled));
        hang_release.cancel();

        // 5. 连接被拒返回 `Unreachable` 且错误消息中绝不泄露 URL / 查询参数。
        let dead_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind temp port");
        let dead_addr = dead_listener.local_addr().expect("dead addr");
        drop(dead_listener);

        let unreachable_err = transport
            .send(
                HttpRequest::new(
                    format!("http://{dead_addr}/private/endpoint?secret=top-secret-val"),
                    true,
                ),
                CancelToken::new(),
            )
            .await
            .expect_err("connection refused");

        match unreachable_err {
            HostingError::Unreachable(msg) => {
                assert!(
                    !msg.contains(&dead_addr.to_string()),
                    "URL 端口不应泄露：{msg}"
                );
                assert!(!msg.contains("private/endpoint"), "URL 路径不应泄露：{msg}");
                assert!(!msg.contains("top-secret-val"), "URL 查询不应泄露：{msg}");
            }

            other => panic!("预期 Unreachable，实际得到 {other:?}"),
        }
    });
}

#[test]
fn reqwest_transport_https_trusted_ca_and_untrusted_self_signed() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    runtime.block_on(async {
        let trusted_server =
            LocalStubServer::start_https(TEST_SERVER_CERT_DER, TEST_SERVER_KEY_DER, |_| async {
                StubHttpReply::new(200, b"tls-ok".to_vec())
            })
            .await;

        let untrusted_server = LocalStubServer::start_https(
            TEST_UNTRUSTED_CERT_DER,
            TEST_UNTRUSTED_KEY_DER,
            |_| async { StubHttpReply::new(200, b"should-fail".to_vec()) },
        )
        .await;

        // 1. 注入测试 CA 根证书后，访问 CA 签发的服务端证书成功返回 200 OK。
        let custom_transport =
            ReqwestHttpTransport::with_extra_roots(vec![CertificateDer::from(TEST_CA_CERT_DER)])
                .expect("transport with custom root");

        let ok_resp = custom_transport
            .send(
                HttpRequest::new(trusted_server.https_url("/api/v4/user"), true),
                CancelToken::new(),
            )
            .await
            .expect("trusted https request should succeed");
        assert_eq!(ok_resp.status_code, 200);
        assert_eq!(ok_resp.body, b"tls-ok");

        // 2. 使用同一自定义根信任配置访问未受信任的自签名证书，应识别为 `UntrustedCertificate` 且不含 URL。
        let custom_untrusted = custom_transport
            .send(
                HttpRequest::new(
                    untrusted_server.https_url("/secret-tls-path?key=leak-check"),
                    true,
                ),
                CancelToken::new(),
            )
            .await
            .expect_err("untrusted cert should fail");

        match custom_untrusted {
            HostingError::UntrustedCertificate(msg) => {
                assert!(!msg.contains("127.0.0.1"), "错误不应含主机地址：{msg}");
                assert!(!msg.contains("secret-tls-path"), "错误不应含路径：{msg}");
                assert!(!msg.contains("leak-check"), "错误不应含参数：{msg}");
            }

            other => panic!("预期 UntrustedCertificate，实际得到 {other:?}"),
        }

        // 3. 使用系统平台证书校验器（`ReqwestHttpTransport::new`）访问未受信任自签名证书同样识别为 `UntrustedCertificate`。
        let platform_transport =
            ReqwestHttpTransport::new_no_proxy().expect("platform loopback transport");
        let platform_untrusted = platform_transport
            .send(
                HttpRequest::new(untrusted_server.https_url("/platform-secret"), true),
                CancelToken::new(),
            )
            .await
            .expect_err("platform verifier should reject self-signed cert");

        match platform_untrusted {
            HostingError::UntrustedCertificate(msg) => {
                assert!(!msg.contains("platform-secret"), "错误不应含路径：{msg}");
            }

            other => panic!("预期 UntrustedCertificate，实际得到 {other:?}"),
        }
    });
}

#[test]
fn error_classification_rate_limits_messages_and_pagination() {
    // 1. 常规状态码与嵌套 JSON 排序键序列化。
    let empty_resp = HttpResponse::new(200, Vec::new(), Vec::new());

    assert_eq!(
        classify_status(
            401,
            br#"{"message":"Bad credentials"}"#,
            &empty_resp,
            1_000.0
        ),
        HostingError::Unauthorized("Bad credentials".to_owned())
    );

    assert_eq!(
        classify_status(
            403,
            br#"{"message":"Resource not accessible by integration"}"#,
            &empty_resp,
            1_000.0
        ),
        HostingError::Forbidden("Resource not accessible by integration".to_owned())
    );

    assert_eq!(
        classify_status(
            404,
            br#"{"message":"404 Project Not Found"}"#,
            &empty_resp,
            1_000.0
        ),
        HostingError::NotFound("404 Project Not Found".to_owned())
    );

    assert_eq!(
        classify_status(
            422,
            br#"{"message":"Validation Failed","errors":[{"message":"A pull request already exists"},"plain error"]}"#,
            &empty_resp,
            1_000.0
        ),
        HostingError::Rejected {
            status: 422,
            message: "Validation Failed\nA pull request already exists\nplain error".to_owned(),
        }
    );

    assert_eq!(
        classify_status(
            405,
            br#"{"message":{"z":"last","a":{"d":4,"b":2}},"error":null,"error_description":123}"#,
            &empty_resp,
            1_000.0
        ),
        HostingError::Rejected {
            status: 405,
            message: r#"{"a":{"b":2,"d":4},"z":"last"}"#.to_owned(),
        }
    );

    assert_eq!(
        classify_status(502, b"<html>Bad Gateway</html>", &empty_resp, 1_000.0),
        HostingError::Server {
            status: 502,
            message: "<html>Bad Gateway</html>".to_owned(),
        }
    );

    // 2. 非 JSON 响应截断前 4096 字节并去除首尾空白。
    let oversized = format!("  {}  ", "x".repeat(4100));
    let extracted = message_in(oversized.as_bytes());
    assert_eq!(extracted.len(), 4094);

    // 3. 限流分类与三类重置时间头。
    let gh_rate_resp = HttpResponse::new(
        403,
        vec![
            ("X-RateLimit-Remaining".to_owned(), "0".to_owned()),
            ("X-RateLimit-Reset".to_owned(), "1700000000".to_owned()),
        ],
        Vec::new(),
    );
    assert_eq!(
        classify_status(
            403,
            br#"{"message":"API rate limit exceeded"}"#,
            &gh_rate_resp,
            1_000.0
        ),
        HostingError::RateLimited {
            reset_epoch_secs: Some(1_700_000_000.0),
            message: "API rate limit exceeded".to_owned(),
        }
    );

    let msg_rate_resp = HttpResponse::new(403, Vec::new(), Vec::new());
    assert_eq!(
        classify_status(
            403,
            br#"{"message":"Secondary Rate Limit"}"#,
            &msg_rate_resp,
            1_000.0
        ),
        HostingError::RateLimited {
            reset_epoch_secs: None,
            message: "Secondary Rate Limit".to_owned(),
        }
    );

    let gl_rate_resp = HttpResponse::new(
        429,
        vec![("RateLimit-Reset".to_owned(), "1700000100".to_owned())],
        Vec::new(),
    );
    assert_eq!(
        classify_status(429, b"Retry later", &gl_rate_resp, 1_000.0),
        HostingError::RateLimited {
            reset_epoch_secs: Some(1_700_000_100.0),
            message: "Retry later".to_owned(),
        }
    );

    let retry_after_resp = HttpResponse::new(
        429,
        vec![("Retry-After".to_owned(), "45".to_owned())],
        Vec::new(),
    );
    assert_eq!(
        classify_status(429, b"Slow down", &retry_after_resp, 2_000.0),
        HostingError::RateLimited {
            reset_epoch_secs: Some(2_045.0),
            message: "Slow down".to_owned(),
        }
    );

    let non_finite_resp = HttpResponse::new(
        429,
        vec![
            ("x-ratelimit-reset".to_owned(), "NaN".to_owned()),
            ("retry-after".to_owned(), "inf".to_owned()),
        ],
        Vec::new(),
    );
    assert_eq!(
        classify_status(429, b"bad headers", &non_finite_resp, 1_000.0),
        HostingError::RateLimited {
            reset_epoch_secs: None,
            message: "bad headers".to_owned(),
        }
    );

    // 4. `Link` 分页头解析。
    let link_resp = HttpResponse::new(
        200,
        vec![(
            "Link".to_owned(),
            r#"<https://api.github.com/repos/o/r/assignees?per_page=100&page=3>; rel="next", <https://api.github.com/repos/o/r/assignees?per_page=100&page=5>; rel="last""#.to_owned(),
        )],
        Vec::new(),
    );
    assert_eq!(next_page(&link_resp), Some(3));

    let last_only = HttpResponse::new(
        200,
        vec![(
            "Link".to_owned(),
            r#"<https://api.github.com/repos/o/r/assignees?page=1>; rel="prev""#.to_owned(),
        )],
        Vec::new(),
    );
    assert_eq!(next_page(&last_only), None);
}

#[test]
fn hosting_client_current_user_headers_and_opaque_provider_error() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current_thread runtime");

    rt.block_on(async {
        let transport = MockHttpTransport::with_handler(|_| {
            Ok(json_response(
                200,
                Vec::new(),
                r#"{"login":"rakuyo","name":"鸡翅"}"#,
            ))
        });

        let runtime = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&transport) as Arc<dyn HttpTransport>
        ));
        let github_client =
            HostingClient::with_static_token(HostingInstance::github(), "secret-token", runtime);

        let user = github_client
            .current_user(CancelToken::new())
            .await
            .expect("github user");

        assert_eq!(
            user,
            HostingUser {
                username: "rakuyo".to_owned(),
                name: Some("鸡翅".to_owned()),
                avatar_url: None,
            }
        );

        let sent = transport.sent_requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].url, "https://api.github.com/user");
        assert_eq!(sent[0].header("authorization"), Some("Bearer secret-token"));
        assert_eq!(
            sent[0].header("accept"),
            Some("application/vnd.github+json")
        );
        assert_eq!(sent[0].header("x-github-api-version"), Some("2022-11-28"));
        assert_eq!(sent[0].header("user-agent"), Some("Spooky"));
        assert!(sent[0].reloads_cache);
        assert!(!sent[0].url.contains("secret-token"));

        // 私有部署 GitLab PAT 与 Password 两种令牌头。
        let gl_instance = HostingInstance {
            service: HostingService::GitLab,
            web_url: "https://git.example.com:8443/gitlab".to_owned(),
        };

        transport.reset(|_| {
            Ok(json_response(
                200,
                Vec::new(),
                r#"{"username":"rakuyo","name":null}"#,
            ))
        });

        let gl_runtime = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&transport) as Arc<dyn HttpTransport>
        ));
        let gl_pat_client = HostingClient::with_static_token(
            gl_instance.clone(),
            "glpat-secret",
            Arc::clone(&gl_runtime),
        );

        let gl_user = gl_pat_client
            .current_user(CancelToken::new())
            .await
            .expect("gitlab pat user");

        assert_eq!(
            gl_user,
            HostingUser {
                username: "rakuyo".to_owned(),
                name: None,
                avatar_url: None,
            }
        );

        let pat_req = &transport.sent_requests()[0];
        assert_eq!(
            pat_req.url,
            "https://git.example.com:8443/gitlab/api/v4/user"
        );
        assert_eq!(pat_req.header("private-token"), Some("glpat-secret"));
        assert_eq!(pat_req.header("authorization"), None);

        // GitLab Password 每次请求调用 TokenProvider 并写入 Bearer 头。
        struct CountingProvider {
            calls: AtomicUsize,
        }

        impl TokenProvider for CountingProvider {
            fn token(
                &self,
                _cancel: CancelToken,
            ) -> Pin<Box<dyn Future<Output = Result<String, HostingError>> + Send + '_>>
            {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok("oauth-token".to_owned()) })
            }
        }

        let provider = Arc::new(CountingProvider {
            calls: AtomicUsize::new(0),
        });
        transport.reset(|_| {
            Ok(json_response(
                200,
                Vec::new(),
                r#"{"username":"rakuyo","name":null}"#,
            ))
        });

        let pwd_client = HostingClient::new(
            gl_instance.clone(),
            HostingAuthentication::Password,
            Arc::clone(&gl_runtime),
            Arc::clone(&provider) as Arc<dyn TokenProvider>,
        );

        let _ = pwd_client
            .current_user(CancelToken::new())
            .await
            .expect("pwd user 1");
        let _ = pwd_client
            .current_user(CancelToken::new())
            .await
            .expect("pwd user 2");

        assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
        let pwd_req = &transport.sent_requests()[0];
        assert_eq!(pwd_req.header("authorization"), Some("Bearer oauth-token"));
        assert_eq!(pwd_req.header("private-token"), None);

        // 旧版 GitLab（无 API v4）返回 404 → Incompatible。
        let old_instance = HostingInstance {
            service: HostingService::GitLab,
            web_url: "https://old.example.com/gitlab".to_owned(),
        };
        transport.reset(|_| {
            Ok(HttpResponse::new(
                404,
                Vec::new(),
                b"<html>Not Found</html>".to_vec(),
            ))
        });

        let old_client = HostingClient::with_static_token(old_instance.clone(), "t", gl_runtime);
        let old_err = old_client
            .current_user(CancelToken::new())
            .await
            .expect_err("old gitlab 404");

        assert_eq!(
            old_err,
            HostingError::Incompatible("old.example.com/gitlab".to_owned())
        );
        assert_eq!(transport.request_count(), 1);

        // 宿主令牌提供方抛出的 ProviderOpaque 无损透传。
        struct FailingProvider;

        impl TokenProvider for FailingProvider {
            fn token(
                &self,
                _cancel: CancelToken,
            ) -> Pin<Box<dyn Future<Output = Result<String, HostingError>> + Send + '_>>
            {
                Box::pin(async {
                    Err(HostingError::ProviderOpaque {
                        request_id: 77,
                        message: "Keychain locked".to_owned(),
                    })
                })
            }
        }

        let empty_transport = MockHttpTransport::with_sequence(Vec::new());
        let empty_runtime = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&empty_transport) as Arc<dyn HttpTransport>
        ));
        let failing_client = HostingClient::new(
            HostingInstance::github(),
            HostingAuthentication::OAuth,
            empty_runtime,
            Arc::new(FailingProvider),
        );

        let err = failing_client
            .current_user(CancelToken::new())
            .await
            .expect_err("opaque error");

        assert_eq!(
            err,
            HostingError::ProviderOpaque {
                request_id: 77,
                message: "Keychain locked".to_owned(),
            }
        );
        assert_eq!(empty_transport.request_count(), 0);
    });
}

#[test]
fn hosting_client_repositories_members_issues_and_raw_channels() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current_thread runtime");

    rt.block_on(async {
        // GitHub 所有者、新建仓库（个人与组织、internal→private）、存在性、多页成员与 Issue 过滤 PR。
        let transport = MockHttpTransport::with_handler(|req| {
            if req.url.ends_with("/user") {
                Ok(json_response(200, Vec::new(), r#"{"login":"rakuyo","name":null}"#))
            } else {
                Ok(json_response(200, Vec::new(), r#"[{"login":"acme"}]"#))
            }
        });
        let runtime = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&transport) as Arc<dyn HttpTransport>,
        ));
        let gh_client = HostingClient::with_static_token(HostingInstance::github(), "t", runtime);

        let owners = gh_client.owners(CancelToken::new()).await.expect("gh owners");
        assert_eq!(
            owners,
            vec![
                HostingOwner {
                    id: "rakuyo".to_owned(),
                    path: "rakuyo".to_owned(),
                    is_user: true,
                },
                HostingOwner {
                    id: "acme".to_owned(),
                    path: "acme".to_owned(),
                    is_user: false,
                },
            ]
        );

        // 新建组织仓库。
        transport.reset(|_| {
            Ok(json_response(
                201,
                Vec::new(),
                r#"{"full_name":"acme/新仓库","html_url":"https://github.com/acme/x","clone_url":"https://github.com/acme/x.git"}"#,
            ))
        });

        let created = gh_client
            .create_repository(
                "新仓库",
                "描述",
                HostingVisibility::Internal,
                &HostingOwner {
                    id: "acme".to_owned(),
                    path: "acme".to_owned(),
                    is_user: false,
                },
                CancelToken::new(),
            )
            .await
            .expect("create org repo");

        assert_eq!(
            created,
            HostingRepository {
                project: "acme/新仓库".to_owned(),
                web_url: Some("https://github.com/acme/x".to_owned()),
                https_url: "https://github.com/acme/x.git".to_owned(),
            }
        );

        let org_req = &transport.sent_requests()[0];
        assert_eq!(org_req.url, "https://api.github.com/orgs/acme/repos");
        let org_body: serde_json::Value =
            serde_json::from_slice(org_req.body.as_deref().unwrap_or_default()).expect("json body");
        assert_eq!(org_body["private"], serde_json::Value::Bool(true));
        assert_eq!(org_body["name"], serde_json::Value::String("新仓库".to_owned()));

        // 新建个人仓库。
        let _ = gh_client
            .create_repository(
                "personal",
                "",
                HostingVisibility::Public,
                &HostingOwner {
                    id: "rakuyo".to_owned(),
                    path: "rakuyo".to_owned(),
                    is_user: true,
                },
                CancelToken::new(),
            )
            .await
            .expect("create user repo");
        assert_eq!(
            transport.sent_requests()[1].url,
            "https://api.github.com/user/repos"
        );

        // 仓库存在性与非 404 错误透传。
        transport.reset(|req| {
            if req.url.ends_with("/repos/o/exists") {
                Ok(json_response(200, Vec::new(), "{}"))
            } else if req.url.ends_with("/repos/o/missing") {
                Ok(json_response(404, Vec::new(), r#"{"message":"Not Found"}"#))
            } else {
                Ok(json_response(500, Vec::new(), r#"{"message":"boom"}"#))
            }
        });
        assert!(
            gh_client
                .repository_exists("o/exists", CancelToken::new())
                .await
                .expect("exists")
        );
        assert!(
            !gh_client
                .repository_exists("o/missing", CancelToken::new())
                .await
                .expect("missing")
        );
        assert_eq!(
            gh_client
                .repository_exists("o/err", CancelToken::new())
                .await
                .expect_err("500 error"),
            HostingError::Server {
                status: 500,
                message: "boom".to_owned(),
            }
        );

        // 多页成员分页。
        transport.reset_sequence(vec![
            Ok(json_response(
                200,
                vec![("Link", r#"<https://api.github.com/repos/o/r/assignees?per_page=100&page=2>; rel="next""#)],
                r#"[{"login":"alice","avatar_url":"https://a.example/1"}]"#,
            )),
            Ok(json_response(
                200,
                Vec::new(),
                r#"[{"login":"bob","avatar_url":null}]"#,
            )),
        ]);

        let members = gh_client
            .members("o/r", CancelToken::new())
            .await
            .expect("members");
        assert_eq!(
            members,
            vec![
                HostingUser {
                    username: "alice".to_owned(),
                    name: None,
                    avatar_url: Some("https://a.example/1".to_owned()),
                },
                HostingUser {
                    username: "bob".to_owned(),
                    name: None,
                    avatar_url: None,
                },
            ]
        );

        // Issue 过滤 PR。
        transport.reset(|_| {
            Ok(json_response(
                200,
                Vec::new(),
                r#"[{"number":3,"title":"崩溃","pull_request":null},{"number":4,"title":"PR","pull_request":{"url":"x"}}]"#,
            ))
        });
        assert_eq!(
            gh_client
                .open_issues("o/r", CancelToken::new())
                .await
                .expect("gh issues"),
            vec![HostingIssue {
                number: 3,
                title: "崩溃".to_owned(),
            }]
        );

        // GitLab：命名空间排序、新建项目、成员仅留 active、Issue 用 iid。
        let gl_runtime = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&transport) as Arc<dyn HttpTransport>,
        ));
        let gl_client =
            HostingClient::with_static_token(HostingInstance::gitlab_com(), "glt", gl_runtime);

        transport.reset(|_| {
            Ok(json_response(
                200,
                Vec::new(),
                r#"[{"id":7,"full_path":"group/sub","kind":"group"},{"id":3,"full_path":"me","kind":"user"},{"id":8,"full_path":"group/b","kind":"group"}]"#,
            ))
        });

        let gl_owners = gl_client.owners(CancelToken::new()).await.expect("gl owners");
        assert_eq!(
            gl_owners.iter().map(|o| o.path.as_str()).collect::<Vec<_>>(),
            vec!["me", "group/sub", "group/b"]
        );

        transport.reset(|_| {
            Ok(json_response(
                201,
                Vec::new(),
                r#"{"path_with_namespace":"group/sub/x","web_url":"https://gitlab.com/group/sub/x","http_url_to_repo":"https://gitlab.com/group/sub/x.git"}"#,
            ))
        });
        let gl_repo = gl_client
            .create_repository(
                "x",
                "desc",
                HostingVisibility::Internal,
                &HostingOwner {
                    id: "7".to_owned(),
                    path: "group/sub".to_owned(),
                    is_user: false,
                },
                CancelToken::new(),
            )
            .await
            .expect("create gl project");
        assert_eq!(gl_repo.project, "group/sub/x");

        let gl_req = &transport.sent_requests()[0];
        let gl_body: serde_json::Value =
            serde_json::from_slice(gl_req.body.as_deref().unwrap_or_default()).expect("gl body");
        assert_eq!(gl_body["namespace_id"], serde_json::json!(7));
        assert_eq!(gl_body["visibility"], serde_json::json!("internal"));

        transport.reset(|_| {
            Ok(json_response(
                200,
                Vec::new(),
                r#"[{"username":"active_u","name":"Active","state":"active","avatar_url":null},{"username":"blocked_u","name":"Blocked","state":"blocked","avatar_url":null}]"#,
            ))
        });
        assert_eq!(
            gl_client
                .members("g/p", CancelToken::new())
                .await
                .expect("gl members"),
            vec![HostingUser {
                username: "active_u".to_owned(),
                name: Some("Active".to_owned()),
                avatar_url: None,
            }]
        );

        transport.reset(|_| Ok(json_response(200, Vec::new(), r#"[{"iid":12,"title":"文档"}]"#)));
        assert_eq!(
            gl_client
                .open_issues("g/p", CancelToken::new())
                .await
                .expect("gl issues"),
            vec![HostingIssue {
                number: 12,
                title: "文档".to_owned(),
            }]
        );

        // 响应 JSON 缺字段时返回 Incompatible。
        transport.reset(|_| Ok(json_response(200, Vec::new(), r#"{"id":1}"#)));
        let decode_err = gh_client
            .owners(CancelToken::new())
            .await
            .expect_err("incompatible json");
        assert!(matches!(decode_err, HostingError::Incompatible(_)));
    });
}

#[test]
fn hosting_client_text_redirects_without_tokens_and_gitlab_project_id_cache() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current_thread runtime");

    rt.block_on(async {
        // 1. `text` 302 绝对与相对 Location 跳转：二次请求不带令牌与自定义头，目标非 2xx 正确分类。
        let blob_url = "https://storage.example.com/logs/12?sig=abc";
        let transport = MockHttpTransport::with_sequence(vec![
            Ok(HttpResponse::new(
                302,
                vec![("Location".to_owned(), blob_url.to_owned())],
                Vec::new(),
            )),
            Ok(HttpResponse::new(200, Vec::new(), b"line-1\nline-2".to_vec())),
        ]);

        let runtime = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&transport) as Arc<dyn HttpTransport>,
        ));
        let gh_client =
            HostingClient::with_static_token(HostingInstance::github(), "secret-token", runtime);

        let log_text = gh_client
            .text("repos/o/r/actions/jobs/12/logs", CancelToken::new())
            .await
            .expect("text via absolute redirect");
        assert_eq!(log_text, "line-1\nline-2");

        let reqs = transport.sent_requests();
        assert_eq!(reqs.len(), 2);
        assert!(!reqs[0].follows_redirects);
        assert_eq!(reqs[0].header("accept"), Some("*/*"));
        assert_eq!(reqs[0].header("authorization"), Some("Bearer secret-token"));

        assert_eq!(reqs[1].url, blob_url);
        assert_eq!(reqs[1].method, "GET");
        assert!(reqs[1].headers.is_empty());
        assert!(reqs[1].body.is_none());
        assert!(reqs[1].reloads_cache);
        assert!(reqs[1].follows_redirects);

        // 相对 Location 解析。
        transport.reset_sequence(vec![
            Ok(HttpResponse::new(
                302,
                vec![("Location".to_owned(), "/raw/trace?sig=rel".to_owned())],
                Vec::new(),
            )),
            Ok(HttpResponse::new(200, Vec::new(), b"rel-body".to_vec())),
        ]);
        let rel_text = gh_client
            .text("repos/o/r/actions/jobs/12/logs", CancelToken::new())
            .await
            .expect("text via relative redirect");
        assert_eq!(rel_text, "rel-body");
        let rel_reqs = transport.sent_requests();
        assert_eq!(rel_reqs[1].url, "https://api.github.com/raw/trace?sig=rel");
        assert!(rel_reqs[1].headers.is_empty());

        // 跳转目标返回 403 → Forbidden。
        transport.reset_sequence(vec![
            Ok(HttpResponse::new(
                302,
                vec![("Location".to_owned(), blob_url.to_owned())],
                Vec::new(),
            )),
            Ok(HttpResponse::new(403, Vec::new(), b"expired".to_vec())),
        ]);
        let expired_err = gh_client
            .text("repos/o/r/actions/jobs/12/logs", CancelToken::new())
            .await
            .expect_err("redirect target 403");
        assert_eq!(expired_err, HostingError::Forbidden("expired".to_owned()));

        // 2. GitLab `%2F` 404 自动搜索数字编号、写入缓存并在后续请求中直接复用；搜不到仍返回 404。
        let gl_transport = MockHttpTransport::with_handler(|req| {
            if req.url.contains("/projects/group%2F") {
                Ok(json_response(404, Vec::new(), r#"{"message":"404 Not Found"}"#))
            } else if req.url.contains("/projects?search=project&per_page=100") {
                Ok(json_response(
                    200,
                    Vec::new(),
                    r#"[{"id":9,"path_with_namespace":"other/project"},{"id":42,"path_with_namespace":"Group/Sub/Project"}]"#,
                ))
            } else if req.url.contains("/projects?search=missing&per_page=100") {
                Ok(json_response(200, Vec::new(), "[]"))
            } else if req.url.contains("/projects/42/issues") {
                Ok(json_response(200, Vec::new(), r#"[{"iid":5,"title":"cached-issue"}]"#))
            } else if req.url.contains("/projects/42/jobs/7/trace") {
                Ok(HttpResponse::new(200, Vec::new(), b"job-trace-ok".to_vec()))
            } else {
                Ok(json_response(404, Vec::new(), r#"{"message":"unexpected"}"#))
            }
        });

        let gl_runtime = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&gl_transport) as Arc<dyn HttpTransport>,
        ));
        let gl_client =
            HostingClient::with_static_token(HostingInstance::gitlab_com(), "glt", gl_runtime);

        let issues = gl_client
            .open_issues("group/sub/project", CancelToken::new())
            .await
            .expect("issues via id fallback");
        assert_eq!(
            issues,
            vec![HostingIssue {
                number: 5,
                title: "cached-issue".to_owned(),
            }]
        );

        let first_round_urls: Vec<String> = gl_transport
            .sent_requests()
            .into_iter()
            .map(|r| r.url)
            .collect();
        assert_eq!(
            first_round_urls,
            vec![
                "https://gitlab.com/api/v4/projects/group%2Fsub%2Fproject/issues?state=opened&order_by=updated_at&per_page=100",
                "https://gitlab.com/api/v4/projects?search=project&per_page=100",
                "https://gitlab.com/api/v4/projects/42/issues?state=opened&order_by=updated_at&per_page=100",
            ]
        );

        // 后续请求（含 `text`）直接命中缓存编号，不再先发 `%2F` 也不再搜索。
        gl_transport.reset(|req| {
            assert!(req.url.contains("/projects/42/"));
            Ok(HttpResponse::new(200, Vec::new(), b"job-trace-ok".to_vec()))
        });
        let trace = gl_client
            .text("projects/group%2Fsub%2Fproject/jobs/7/trace", CancelToken::new())
            .await
            .expect("cached project id text");
        assert_eq!(trace, "job-trace-ok");
        assert_eq!(gl_transport.request_count(), 1);

        // 搜不到的路径维持原始 404，并发送了 2 次请求（原始 + 搜索）。
        gl_transport.reset(|req| {
            if req.url.contains("/projects/group%2Fmissing/") {
                Ok(json_response(404, Vec::new(), r#"{"message":"404 Not Found"}"#))
            } else {
                Ok(json_response(200, Vec::new(), "[]"))
            }
        });
        let missing_err = gl_client
            .open_issues("group/missing", CancelToken::new())
            .await
            .expect_err("still 404");
        assert_eq!(missing_err, HostingError::NotFound("404 Not Found".to_owned()));
        assert_eq!(gl_transport.request_count(), 2);
    });
}

#[test]
fn security_privacy_diagnostics_and_debug_redaction() {
    // 验证各类类型 `Debug` 脱敏。
    let oauth = OAuthToken {
        access_token: "super-access-secret".to_owned(),
        refresh_token: Some("super-refresh-secret".to_owned()),
        expires_at_epoch_secs: Some(1_800_000_000.0),
    };
    let oauth_debug = format!("{oauth:?}");
    assert!(!oauth_debug.contains("super-access-secret"));
    assert!(!oauth_debug.contains("super-refresh-secret"));
    assert!(oauth_debug.contains("[REDACTED]"));

    let auth = DeviceAuthorization {
        device_code: "super-device-secret".to_owned(),
        user_code: "ABCD-EFGH".to_owned(),
        verification_url: "https://github.com/login/device".to_owned(),
        interval: 5,
        expires_at_epoch_secs: 1_800_000_900.0,
    };
    let auth_debug = format!("{auth:?}");
    assert!(!auth_debug.contains("super-device-secret"));
    assert!(auth_debug.contains("[REDACTED]"));
    assert!(auth_debug.contains("ABCD-EFGH"));

    let provider = StaticTokenProvider::new("static-secret-tok");
    let provider_debug = format!("{provider:?}");
    assert!(!provider_debug.contains("static-secret-tok"));
    assert!(provider_debug.contains("[REDACTED]"));

    // 验证单线程运行时在诊断接收端下所有失败路径日志与错误均不含令牌与密码。
    let sink = Arc::new(MemoryDiagnosticsSink::default());
    let subscriber =
        SpookyTracingSubscriber::with_sink(Arc::clone(&sink) as Arc<dyn DiagnosticsSink>);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current_thread runtime");

    let secret_token = "ghp_ultra_secret_token_999";
    let secret_password = "ultra_secret_password_888";

    tracing::subscriber::with_default(subscriber, || {
        rt.block_on(async {
            let transport = MockHttpTransport::with_sequence(vec![
                Ok(json_response(
                    401,
                    Vec::new(),
                    r#"{"message":"Bad credentials"}"#,
                )),
                Ok(HttpResponse::new(500, Vec::new(), b"server fail".to_vec())),
                Ok(HttpResponse::new(200, Vec::new(), b"{bad json".to_vec())),
                Ok(json_response(
                    400,
                    Vec::new(),
                    r#"{"error":"invalid_grant","error_description":"wrong credentials"}"#,
                )),
            ]);

            let runtime = Arc::new(HostingRuntime::with_transport(
                Arc::clone(&transport) as Arc<dyn HttpTransport>
            ));
            let client =
                HostingClient::with_static_token(HostingInstance::github(), secret_token, runtime);

            let err1 = client
                .current_user(CancelToken::new())
                .await
                .expect_err("401");
            let err2 = client
                .text("repos/o/r/logs", CancelToken::new())
                .await
                .expect_err("500");
            let err3 = client
                .owners(CancelToken::new())
                .await
                .expect_err("bad json");

            let grant = GitLabPasswordGrant::new(
                HostingInstance::gitlab_com(),
                Arc::clone(&transport) as Arc<dyn HttpTransport>,
            );
            let err4 = grant
                .token("rakuyo", secret_password, CancelToken::new())
                .await
                .expect_err("invalid grant");

            for err in [err1, err2, err3, err4] {
                let debug_str = format!("{err:?}");
                let display_str = err.to_string();
                assert!(!debug_str.contains(secret_token));
                assert!(!display_str.contains(secret_token));
                assert!(!debug_str.contains(secret_password));
                assert!(!display_str.contains(secret_password));
            }
        });
    });

    let logs = sink.snapshot();
    assert_eq!(logs.len(), 3);

    for entry_log in &logs {
        assert_eq!(entry_log.category, "HostingClient");
        assert_eq!(entry_log.level, DiagnosticLevel::Error);
        assert!(!entry_log.message.contains(secret_token));
        assert!(!entry_log.message.contains(secret_password));

        for entry in &entry_log.fields {
            assert!(
                matches!(entry.label.as_str(), "method" | "status"),
                "仅允许记录公开的 method 与 status 字段，实际为：{}",
                entry.label
            );

            match &entry.value {
                DiagnosticField::Public(val) => {
                    assert!(!val.contains(secret_token));
                    assert!(!val.contains(secret_password));
                }

                DiagnosticField::Private(val) => {
                    panic!("不应记录未脱敏私有字段：{val}");
                }
            }
        }
    }
}

#[test]
fn github_device_flow_start_polling_cancellation_and_refresh() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current_thread runtime");

    rt.block_on(async {
        let sleeper = Arc::new(FakeSleeper::default());
        let transport = MockHttpTransport::with_sequence(vec![
            Ok(json_response(
                200,
                Vec::new(),
                r#"{"device_code":"dc","user_code":"WDJB-MJHT","verification_uri":"https://github.com/login/device","expires_in":900,"interval":5}"#,
            )),
            Ok(json_response(200, Vec::new(), r#"{"error":"authorization_pending"}"#)),
            Ok(json_response(200, Vec::new(), r#"{"error":"slow_down","interval":10}"#)),
            Ok(json_response(
                200,
                Vec::new(),
                r#"{"access_token":"ghu_token","expires_in":28800,"refresh_token":"ghr_token"}"#,
            )),
        ]);

        let flow = GitHubDeviceFlow::with_sleeper(
            "Ov23liMkZicKtgDk5XnB",
            Arc::clone(&transport) as Arc<dyn HttpTransport>,
            Arc::clone(&sleeper) as Arc<dyn DeviceFlowSleeper>,
        );

        let authorization = flow.start(CancelToken::new()).await.expect("start flow");
        assert_eq!(authorization.user_code, "WDJB-MJHT");
        assert_eq!(
            authorization.verification_url,
            "https://github.com/login/device"
        );
        assert_eq!(authorization.interval, 5);

        let before = now_epoch_secs();
        let token = flow
            .token(&authorization, CancelToken::new())
            .await
            .expect("poll token");
        let after = now_epoch_secs();

        assert_eq!(token.access_token, "ghu_token");
        assert_eq!(token.refresh_token.as_deref(), Some("ghr_token"));
        let expires_at = token.expires_at_epoch_secs.expect("expires_at");
        assert!(expires_at >= before + 28_800.0 && expires_at <= after + 28_800.0);

        assert_eq!(
            sleeper.recorded(),
            vec![
                Duration::from_secs(5),
                Duration::from_secs(5),
                Duration::from_secs(10),
            ]
        );

        let sent = transport.sent_requests();
        assert_eq!(
            String::from_utf8(sent[0].body.clone().unwrap_or_default()).expect("utf8"),
            "client_id=Ov23liMkZicKtgDk5XnB&scope=repo%20read%3Aorg"
        );

        // `slow_down` 未带新间隔时按 +5 秒递增，且无 `expires_in` / `refresh_token` 视为不过期。
        let sleeper2 = Arc::new(FakeSleeper::default());
        transport.reset_sequence(vec![
            Ok(json_response(200, Vec::new(), r#"{"error":"slow_down"}"#)),
            Ok(json_response(200, Vec::new(), r#"{"access_token":"gho_plain"}"#)),
        ]);
        let flow2 = GitHubDeviceFlow::with_sleeper(
            "cid",
            Arc::clone(&transport) as Arc<dyn HttpTransport>,
            Arc::clone(&sleeper2) as Arc<dyn DeviceFlowSleeper>,
        );
        let plain = flow2
            .token(&authorization, CancelToken::new())
            .await
            .expect("plain token");
        assert_eq!(
            plain,
            OAuthToken {
                access_token: "gho_plain".to_owned(),
                refresh_token: None,
                expires_at_epoch_secs: None,
            }
        );
        assert!(!plain.needs_refresh_at(now_epoch_secs()));
        assert_eq!(
            sleeper2.recorded(),
            vec![Duration::from_secs(5), Duration::from_secs(10)]
        );

        // 拒绝、过期与等待期取消。
        transport.reset(|_| Ok(json_response(200, Vec::new(), r#"{"error":"access_denied"}"#)));
        assert_eq!(
            flow2
                .token(&authorization, CancelToken::new())
                .await
                .expect_err("denied"),
            HostingError::AuthorizationDenied
        );

        transport.reset(|_| Ok(json_response(200, Vec::new(), r#"{"error":"expired_token"}"#)));
        assert_eq!(
            flow2
                .token(&authorization, CancelToken::new())
                .await
                .expect_err("expired"),
            HostingError::AuthorizationExpired
        );

        let cancel_sleeper = Arc::new(FakeSleeper::default());
        *cancel_sleeper.cancel_on_call.lock().expect("lock") = Some(1);
        let flow_cancel = GitHubDeviceFlow::with_sleeper(
            "cid",
            Arc::clone(&transport) as Arc<dyn HttpTransport>,
            cancel_sleeper,
        );
        assert_eq!(
            flow_cancel
                .token(&authorization, CancelToken::new())
                .await
                .expect_err("cancelled during sleep"),
            HostingError::Cancelled
        );

        // 刷新令牌成功与各种失败（含零重试校验）。
        transport.reset(|_| {
            Ok(json_response(
                200,
                Vec::new(),
                r#"{"access_token":"ghu_new","expires_in":28800,"refresh_token":"ghr_new"}"#,
            ))
        });

        let r_before = now_epoch_secs();
        let renewed = flow
            .refresh("ghr_old", CancelToken::new())
            .await
            .expect("refresh ok");
        let r_after = now_epoch_secs();

        assert_eq!(renewed.access_token, "ghu_new");
        assert_eq!(renewed.refresh_token.as_deref(), Some("ghr_new"));
        let r_exp = renewed.expires_at_epoch_secs.expect("r_exp");
        assert!(r_exp >= r_before + 28_800.0 && r_exp <= r_after + 28_800.0);
        assert_eq!(
            String::from_utf8(
                transport.sent_requests()[0]
                    .body
                    .clone()
                    .unwrap_or_default()
            )
            .expect("utf8"),
            "client_id=Ov23liMkZicKtgDk5XnB&grant_type=refresh_token&refresh_token=ghr_old"
        );

        let unauthorized_cases = [
            (
                200,
                r#"{"error":"bad_refresh_token","error_description":"expired 200"}"#,
                "expired 200",
            ),
            (
                400,
                r#"{"error":"bad_refresh_token","error_description":"expired 400"}"#,
                "expired 400",
            ),
            (
                200,
                r#"{"error":"invalid_grant","error_description":"revoked 200"}"#,
                "revoked 200",
            ),
            (
                400,
                r#"{"error":"invalid_grant","error_description":"invalid 400"}"#,
                "invalid 400",
            ),
            (401, r#"{"message":"Bad credentials"}"#, "Bad credentials"),
        ];

        for (status, body, expected_msg) in unauthorized_cases {
            transport.reset(move |_| Ok(json_response(status, Vec::new(), body)));
            let err = flow
                .refresh("ghr_old", CancelToken::new())
                .await
                .expect_err("unauthorized refresh");
            assert_eq!(err, HostingError::Unauthorized(expected_msg.to_owned()));
            assert_eq!(transport.request_count(), 1);
        }

        transport.reset(|_| {
            Ok(json_response(
                200,
                Vec::new(),
                r#"{"error":"incorrect_client_credentials","error_description":"bad client"}"#,
            ))
        });
        assert_eq!(
            flow.refresh("ghr_old", CancelToken::new())
                .await
                .expect_err("rejected"),
            HostingError::Rejected {
                status: 400,
                message: "bad client".to_owned(),
            }
        );

        transport.reset(|_| Ok(json_response(200, Vec::new(), "{}")));
        assert_eq!(
            flow.refresh("ghr_old", CancelToken::new())
                .await
                .expect_err("empty 200"),
            HostingError::Incompatible(String::new())
        );

        transport.reset(|_| Ok(HttpResponse::new(502, Vec::new(), b"Bad Gateway".to_vec())));
        assert_eq!(
            flow.refresh("ghr_old", CancelToken::new())
                .await
                .expect_err("502"),
            HostingError::Server {
                status: 502,
                message: "Bad Gateway".to_owned(),
            }
        );
        assert_eq!(transport.request_count(), 1);

        transport.reset(|_| Err(HostingError::Unreachable("timed out".to_owned())));
        assert_eq!(
            flow.refresh("ghr_old", CancelToken::new())
                .await
                .expect_err("network failure"),
            HostingError::Unreachable("timed out".to_owned())
        );
        assert_eq!(transport.request_count(), 1);

        // `with_base_url` 搭配本地 HTTP 替身验证真实网络调用路径。
        let local_server = LocalStubServer::start_http(|_| async {
            StubHttpReply::new(
                200,
                br#"{"device_code":"local-dc","user_code":"LOC-1","verification_uri":"https://github.com/login/device","expires_in":60,"interval":1}"#.to_vec(),
            )
        })
        .await;
        let real_transport = Arc::new(ReqwestHttpTransport::new_no_proxy().expect("transport"));
        let local_flow = GitHubDeviceFlow::with_base_url(
            "local-cid",
            local_server.http_url(""),
            real_transport,
            Arc::new(FakeSleeper::default()),
        );
        let local_auth = local_flow
            .start(CancelToken::new())
            .await
            .expect("local start");
        assert_eq!(local_auth.user_code, "LOC-1");
    });
}

#[test]
fn gitlab_password_grant_token_refresh_boundaries_and_zero_retries() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current_thread runtime");

    rt.block_on(async {
        let instance = HostingInstance {
            service: HostingService::GitLab,
            web_url: "https://git.example.com:8443/gitlab".to_owned(),
        };

        let transport = MockHttpTransport::with_handler(|_| {
            Ok(json_response(
                200,
                Vec::new(),
                r#"{"access_token":"at","token_type":"Bearer","expires_in":7200,"refresh_token":"rt","scope":"api","created_at":1}"#,
            ))
        });

        let grant = GitLabPasswordGrant::new(
            instance,
            Arc::clone(&transport) as Arc<dyn HttpTransport>,
        );

        let before = now_epoch_secs();
        let token = grant
            .token("rakuyo", "p@ss word", CancelToken::new())
            .await
            .expect("password token");
        let after = now_epoch_secs();

        assert_eq!(token.access_token, "at");
        assert_eq!(token.refresh_token.as_deref(), Some("rt"));
        let exp = token.expires_at_epoch_secs.expect("expires_at");
        assert!(exp >= before + 7200.0 && exp <= after + 7200.0);

        let sent = transport.sent_requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].url, "https://git.example.com:8443/gitlab/oauth/token");
        assert!(!sent[0].url.contains("p%40ss") && !sent[0].url.contains("p@ss"));
        assert_eq!(sent[0].method, "POST");
        assert_eq!(
            sent[0].header("content-type"),
            Some("application/x-www-form-urlencoded")
        );
        let form = String::from_utf8(sent[0].body.clone().unwrap_or_default()).expect("utf8");
        assert_eq!(
            form,
            "grant_type=password&password=p%40ss%20word&scope=api&username=rakuyo"
        );
        assert!(!form.contains("client_id"));

        // 续期响应不带 expires_in 视为不过期。
        transport.reset(|_| {
            Ok(json_response(
                200,
                Vec::new(),
                r#"{"access_token":"at2","refresh_token":"rt2"}"#,
            ))
        });
        let local_grant = GitLabPasswordGrant::new(
            HostingInstance {
                service: HostingService::GitLab,
                web_url: "http://10.0.0.5:8080".to_owned(),
            },
            Arc::clone(&transport) as Arc<dyn HttpTransport>,
        );
        let renewed = local_grant
            .refresh("rt", CancelToken::new())
            .await
            .expect("refresh ok");
        assert_eq!(
            renewed,
            OAuthToken {
                access_token: "at2".to_owned(),
                refresh_token: Some("rt2".to_owned()),
                expires_at_epoch_secs: None,
            }
        );
        assert_eq!(
            transport.sent_requests()[0].url,
            "http://10.0.0.5:8080/oauth/token"
        );
        assert_eq!(
            String::from_utf8(
                transport.sent_requests()[0]
                    .body
                    .clone()
                    .unwrap_or_default()
            )
            .expect("utf8"),
            "grant_type=refresh_token&refresh_token=rt"
        );

        // `needs_refresh_at` 边界测试。
        let now = 1_700_000_000.0;
        let cases = [
            (Some(now + 59.9), Some("r"), true),
            (Some(now + 60.0), Some("r"), false),
            (Some(now + 61.0), Some("r"), false),
            (Some(now), None, false),
            (None, Some("r"), false),
        ];

        for (expires_at, refresh_tok, expected) in cases {
            let candidate = OAuthToken {
                access_token: "a".to_owned(),
                refresh_token: refresh_tok.map(str::to_owned),
                expires_at_epoch_secs: expires_at,
            };

            assert_eq!(candidate.needs_refresh_at(now), expected);
        }

        // 三种授权错误码与 `invalid_scope`，且每次仅发 1 次请求。
        let gl_grant = GitLabPasswordGrant::new(
            HostingInstance::gitlab_com(),
            Arc::clone(&transport) as Arc<dyn HttpTransport>,
        );

        let err_cases = [
            (
                400,
                "invalid_grant",
                HostingError::PasswordRejected(
                    "The provided authorization grant is invalid.".to_owned(),
                ),
            ),
            (
                401,
                "invalid_client",
                HostingError::ClientCredentialsRequired(
                    "The provided authorization grant is invalid.".to_owned(),
                ),
            ),
            (
                400,
                "unsupported_grant_type",
                HostingError::PasswordGrantUnsupported(
                    "The provided authorization grant is invalid.".to_owned(),
                ),
            ),
            (
                400,
                "invalid_scope",
                HostingError::Rejected {
                    status: 400,
                    message: "invalid_scope\nThe provided authorization grant is invalid."
                        .to_owned(),
                },
            ),
        ];

        for (status, code, expected) in err_cases {
            let body = format!(
                r#"{{"error":"{code}","error_description":"The provided authorization grant is invalid."}}"#
            );
            transport.reset(move |_| Ok(json_response(status, Vec::new(), &body)));

            let err = gl_grant
                .token("u", "p", CancelToken::new())
                .await
                .expect_err("grant failure");
            assert_eq!(err, expected);
            assert_eq!(transport.request_count(), 1);
        }

        // 续期遇到 `invalid_grant` → `Unauthorized`。
        transport.reset(|_| {
            Ok(json_response(
                400,
                Vec::new(),
                r#"{"error":"invalid_grant","error_description":"expired"}"#,
            ))
        });
        assert_eq!(
            gl_grant
                .refresh("rt", CancelToken::new())
                .await
                .expect_err("refresh invalid_grant"),
            HostingError::Unauthorized("expired".to_owned())
        );

        // 5xx 与网络故障绝不重试。
        transport.reset(|_| Ok(HttpResponse::new(502, Vec::new(), b"Bad Gateway".to_vec())));
        assert_eq!(
            gl_grant
                .token("u", "p", CancelToken::new())
                .await
                .expect_err("502"),
            HostingError::Server {
                status: 502,
                message: "Bad Gateway".to_owned(),
            }
        );
        assert_eq!(transport.request_count(), 1);

        transport.reset(|_| Err(HostingError::Unreachable("timed out".to_owned())));
        assert_eq!(
            gl_grant
                .token("u", "p", CancelToken::new())
                .await
                .expect_err("unreachable"),
            HostingError::Unreachable("timed out".to_owned())
        );
        assert_eq!(transport.request_count(), 1);
    });
}

#[test]
fn loopback_url_detection_covers_ipv4_ipv6_and_localhost() {
    assert!(is_loopback_url("http://127.0.0.1:8080/api/v4/user"));
    assert!(is_loopback_url("https://localhost/api/v4/user"));
    assert!(is_loopback_url("http://LOCALHOST:3000/user"));
    assert!(is_loopback_url("http://[::1]:8443/api/v4/user"));
    assert!(!is_loopback_url("https://api.github.com/user"));
    assert!(!is_loopback_url("https://192.168.1.10/api/v4/user"));
    assert!(!is_loopback_url("not-a-valid-url"));
}

#[test]
fn same_host_bytes_attaches_token_only_on_same_host_and_drops_on_redirect() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    rt.block_on(async {
        let transport = MockHttpTransport::with_handler(|_| {
            Ok(HttpResponse::new(200, Vec::new(), b"PNGDATA".to_vec()))
        });
        let runtime = Arc::new(HostingRuntime::with_transport(
            Arc::clone(&transport) as Arc<dyn HttpTransport>
        ));

        let github_client = HostingClient::with_static_token(
            HostingInstance::github(),
            "secret-gh-token",
            Arc::clone(&runtime),
        );

        // 同主机（大小写不敏感）时带 Bearer 令牌并返回字节体。
        let bytes = github_client
            .same_host_bytes(
                "https://GITHUB.COM/owner/repo/assets/1",
                1024,
                CancelToken::new(),
            )
            .await
            .expect("same host fetch");
        assert_eq!(bytes, Some(b"PNGDATA".to_vec()));

        let sent = transport.sent_requests();
        assert_eq!(sent.len(), 1);
        assert!(!sent[0].follows_redirects);
        assert_eq!(
            sent[0].header("authorization"),
            Some("Bearer secret-gh-token")
        );

        // 跨主机、不同端口或非 HTTP(S) 协议一律直接拒绝，绝不发送任何请求或认证令牌。
        transport.reset(|_| Ok(HttpResponse::new(200, Vec::new(), b"LEAK".to_vec())));
        assert_eq!(
            github_client
                .same_host_bytes(
                    "https://evil.example.com/steal.png",
                    1024,
                    CancelToken::new()
                )
                .await
                .expect("cross host"),
            None
        );
        assert_eq!(
            github_client
                .same_host_bytes(
                    "https://github.com:8443/owner/repo/assets/1",
                    1024,
                    CancelToken::new()
                )
                .await
                .expect("different port"),
            None
        );
        assert_eq!(
            github_client
                .same_host_bytes("file:///etc/passwd", 1024, CancelToken::new())
                .await
                .expect("non http"),
            None
        );
        assert_eq!(transport.request_count(), 0);

        // 超过 max_bytes 或 404/410 返回 Ok(None)。
        transport.reset(|_| Ok(HttpResponse::new(200, Vec::new(), vec![1; 16])));
        assert_eq!(
            github_client
                .same_host_bytes(
                    "https://github.com/owner/repo/assets/big",
                    8,
                    CancelToken::new()
                )
                .await
                .expect("oversized"),
            None
        );

        transport.reset(|_| Ok(HttpResponse::new(404, Vec::new(), Vec::new())));
        assert_eq!(
            github_client
                .same_host_bytes(
                    "https://github.com/owner/repo/assets/missing",
                    1024,
                    CancelToken::new()
                )
                .await
                .expect("404"),
            None
        );

        // GitLab 3xx 跳转至 CDN 时剥离认证头再跟随。
        let gitlab_instance = HostingInstance {
            service: HostingService::GitLab,
            web_url: "https://gitlab.example.com".to_owned(),
        };
        let gitlab_client =
            HostingClient::with_static_token(gitlab_instance, "glpat-secret", runtime);

        transport.reset_sequence(vec![
            Ok(HttpResponse::new(
                302,
                vec![(
                    "Location".to_owned(),
                    "https://cdn.example.com/signed/image.png".to_owned(),
                )],
                Vec::new(),
            )),
            Ok(HttpResponse::new(200, Vec::new(), b"CDN_IMG".to_vec())),
        ]);

        let redirected = gitlab_client
            .same_host_bytes(
                "https://gitlab.example.com/group/repo/uploads/1/image.png",
                1024,
                CancelToken::new(),
            )
            .await
            .expect("redirected");
        assert_eq!(redirected, Some(b"CDN_IMG".to_vec()));

        let redirect_requests = transport.sent_requests();
        assert_eq!(redirect_requests.len(), 2);
        assert_eq!(
            redirect_requests[0].header("private-token"),
            Some("glpat-secret")
        );
        assert_eq!(redirect_requests[1].header("private-token"), None);
        assert_eq!(redirect_requests[1].header("authorization"), None);
        assert!(redirect_requests[1].follows_redirects);
    });
}
