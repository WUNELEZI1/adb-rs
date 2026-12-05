//! `adb mdns check` / `adb mdns services` —— 局域网 ADB 服务发现。
//!
//! 只实现客户端侧的 mDNS 查询（PTR/SRV/A），用于发现开启了无线调试的设备；
//! 配对（`adb pair`）需要 SPAKE2 + TLS，不在本模块范围内。

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use crate::error::Result;

const MDNS_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MDNS_PORT: u16 = 5353;
const SERVICES: [&str; 2] = ["_adb-tls-connect._tcp.local", "_adb-tls-pairing._tcp.local"];

/// `adb mdns check`：能否在 5353 上监听（有别的 mDNS 守护进程时可能失败）。
pub fn check() -> Result<()> {
    match UdpSocket::bind(("0.0.0.0", MDNS_PORT)) {
        Ok(_) => println!("mdns daemon available"),
        Err(e) => println!("mdns daemon unavailable ({e})"),
    }
    Ok(())
}

/// `adb mdns services`：发 PTR 查询并收集 1.5 秒内的应答。
pub fn services() -> Result<()> {
    let sock = UdpSocket::bind(("0.0.0.0", 0))?;
    sock.set_read_timeout(Some(Duration::from_millis(200)))?;
    sock.set_multicast_ttl_v4(255).ok();

    let mut packet = Vec::new();
    packet.extend_from_slice(&[0, 0, 0, 0]); // id, flags
    packet.extend_from_slice(&(SERVICES.len() as u16).to_be_bytes()); // qdcount
    packet.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]); // an/ns/ar
    for svc in SERVICES {
        encode_name(&mut packet, svc);
        packet.extend_from_slice(&12u16.to_be_bytes()); // PTR
        packet.extend_from_slice(&0x8001u16.to_be_bytes()); // IN + 单播应答
    }
    let _ = sock.send_to(&packet, (MDNS_ADDR, MDNS_PORT));

    let mut names: Vec<String> = Vec::new();
    let mut srvs: Vec<(String, u16, String)> = Vec::new();
    let mut addrs: Vec<(String, Ipv4Addr)> = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(1500);
    let mut buf = [0u8; 9000];
    while Instant::now() < deadline {
        let (n, _) = match sock.recv_from(&mut buf) {
            Ok(v) => v,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                continue;
            }
            Err(_) => break,
        };
        parse_response(&buf[..n], &mut names, &mut srvs, &mut addrs);
    }

    println!("List of discovered mdns services");
    for (instance, port, target) in &srvs {
        let ip = addrs
            .iter()
            .find(|(host, _)| host.eq_ignore_ascii_case(target))
            .map(|(_, ip)| ip.to_string())
            .unwrap_or_else(|| target.clone());
        let short = instance.trim_end_matches(".local").trim_end_matches('.');
        println!("{short}\t{port}\t{ip}:{port}");
    }
    // 只有 PTR 没有 SRV 时也列出来（有些实现分开发送）。
    for n in names {
        if !srvs.iter().any(|(i, _, _)| i == &n) {
            let short = n.trim_end_matches(".local").trim_end_matches('.');
            println!("{short}\tunknown\tunknown");
        }
    }
    Ok(())
}

fn encode_name(out: &mut Vec<u8>, name: &str) {
    for label in name.split('.').filter(|l| !l.is_empty()) {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
}

/// 读一个（可能带压缩指针的）域名，返回名字与消耗的字节数。
fn read_name(buf: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut consumed = 0usize;
    let mut jumped = false;
    let mut guard = 0;
    loop {
        guard += 1;
        if guard > 64 || pos >= buf.len() {
            return None;
        }
        let len = buf[pos] as usize;
        if len == 0 {
            if !jumped {
                consumed += 1;
            }
            break;
        }
        if len & 0xC0 == 0xC0 {
            if pos + 1 >= buf.len() {
                return None;
            }
            let ptr = ((len & 0x3F) << 8) | buf[pos + 1] as usize;
            if !jumped {
                consumed += 2;
            }
            jumped = true;
            pos = ptr;
            continue;
        }
        if pos + 1 + len > buf.len() {
            return None;
        }
        labels.push(String::from_utf8_lossy(&buf[pos + 1..pos + 1 + len]).into_owned());
        if !jumped {
            consumed += 1 + len;
        }
        pos += 1 + len;
    }
    Some((labels.join("."), consumed))
}

fn parse_response(
    buf: &[u8],
    ptrs: &mut Vec<String>,
    srvs: &mut Vec<(String, u16, String)>,
    addrs: &mut Vec<(String, Ipv4Addr)>,
) {
    if buf.len() < 12 {
        return;
    }
    let qd = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let an = u16::from_be_bytes([buf[6], buf[7]]) as usize;
    let mut pos = 12;
    for _ in 0..qd {
        let Some((_, used)) = read_name(buf, pos) else {
            return;
        };
        pos += used + 4;
    }
    for _ in 0..an {
        let Some((name, used)) = read_name(buf, pos) else {
            return;
        };
        pos += used;
        if pos + 10 > buf.len() {
            return;
        }
        let rtype = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let rdlen = u16::from_be_bytes([buf[pos + 8], buf[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlen > buf.len() {
            return;
        }
        match rtype {
            12 => {
                if let Some((target, _)) = read_name(buf, pos) {
                    ptrs.push(target);
                }
            }
            33 => {
                if rdlen >= 6 {
                    let port = u16::from_be_bytes([buf[pos + 4], buf[pos + 5]]);
                    if let Some((target, _)) = read_name(buf, pos + 6) {
                        srvs.push((name, port, target));
                    }
                }
            }
            1 if rdlen == 4 => {
                addrs.push((
                    name,
                    Ipv4Addr::new(buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]),
                ));
            }
            _ => {}
        }
        pos += rdlen;
    }
}

/// 供外部构造 socket 地址（保留给将来的配对实现）。
#[allow(dead_code)]
pub fn mdns_socket_addr() -> SocketAddr {
    SocketAddr::from((MDNS_ADDR, MDNS_PORT))
}
