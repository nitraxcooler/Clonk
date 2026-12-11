//! Minimal Ethernet protocol stack: ARP, IPv4, ICMP echo and UDP/DHCP.
//!
//! This sits on top of the e1000 link layer in [`crate::drivers::net`]. The
//! guest starts with the QEMU user-mode networking defaults (10.0.2.15/24 via
//! 10.0.2.2) and can renew its lease with the `dhcp` shell command. The stack
//! is small on purpose: ARP resolution, IPv4 header construction/validation,
//! ICMP echo request/reply, and just enough UDP for a DHCP client. That is
//! enough to prove end-to-end connectivity and configuration.
//!
//! All entry points run from kernel shell commands with interrupts enabled,
//! so the receive wait uses `hlt` to let QEMU service its network backend.

use core::ptr;

use crate::drivers::net::{net_info, net_receive, net_transmit, NetInfo};
use crate::support::serial::{serial_put_dec, serial_putc, serial_puts};
use crate::support::time::time_uptime_ticks;

pub const ETH_ALEN: usize = 6;
const ETH_HDR_LEN: usize = 14;
const ETHERTYPE_IPV4: u16 = 0x0800;
const ETHERTYPE_ARP: u16 = 0x0806;

const IP_PROTO_ICMP: u8 = 1;
const IP_PROTO_TCP: u8 = 6;
const IP_PROTO_UDP: u8 = 17;
const ICMP_ECHO_REPLY: u8 = 0;
const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_ID: u16 = 0x434C;

const DHCP_SERVER_PORT: u16 = 67;
const DHCP_CLIENT_PORT: u16 = 68;
const DHCP_XID: u32 = 0x434C_4F4E; // "CLON"
const DHCP_OPT_MSG_TYPE: u8 = 53;
const DHCP_OPT_REQUESTED_IP: u8 = 50;
const DHCP_OPT_SERVER_ID: u8 = 54;
const DHCP_OPT_SUBNET_MASK: u8 = 1;
const DHCP_OPT_ROUTER: u8 = 3;
const DHCP_OPT_DNS: u8 = 6;
const DHCP_DISCOVER: u8 = 1;
const DHCP_OFFER: u8 = 2;
const DHCP_REQUEST: u8 = 3;
const DHCP_ACK: u8 = 5;

const ARP_REQUEST: u16 = 1;
const ARP_REPLY: u16 = 2;

const FRAME_BUF_LEN: usize = 1536;
const ARP_CACHE_LEN: usize = 8;
const TICKS_PER_SECOND: u64 = 100;

#[repr(C)]
#[derive(Clone, Copy)]
struct ArpEntry {
    ip: [u8; 4],
    mac: [u8; 6],
    valid: bool,
}

const EMPTY_ARP: ArpEntry = ArpEntry {
    ip: [0; 4],
    mac: [0; 6],
    valid: false,
};

static mut STACK_READY: bool = false;
static mut OUR_MAC: [u8; 6] = [0; 6];
static mut OUR_IP: [u8; 4] = [10, 0, 2, 15];
static mut GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
static mut NETMASK: [u8; 4] = [255, 255, 255, 0];
static mut DNS_IP: [u8; 4] = [10, 0, 2, 3];

static mut ARP_CACHE: [ArpEntry; ARP_CACHE_LEN] = [EMPTY_ARP; ARP_CACHE_LEN];
static mut ARP_NEXT: usize = 0;

static mut RX_FRAME: [u8; FRAME_BUF_LEN] = [0; FRAME_BUF_LEN];
static mut TX_FRAME: [u8; FRAME_BUF_LEN] = [0; FRAME_BUF_LEN];

// ---------- byte helpers ----------

#[inline]
fn be16(value: u16) -> [u8; 2] {
    [(value >> 8) as u8, value as u8]
}

#[inline]
fn read_be16(data: &[u8], offset: usize) -> u16 {
    ((data[offset] as u16) << 8) | data[offset + 1] as u16
}

#[inline]
fn read_be32(data: &[u8], offset: usize) -> u32 {
    ((data[offset] as u32) << 24)
        | ((data[offset + 1] as u32) << 16)
        | ((data[offset + 2] as u32) << 8)
        | data[offset + 3] as u32
}

fn write_be16(data: &mut [u8], offset: usize, value: u16) {
    data[offset] = (value >> 8) as u8;
    data[offset + 1] = value as u8;
}

fn write_be32(data: &mut [u8], offset: usize, value: u32) {
    data[offset] = (value >> 24) as u8;
    data[offset + 1] = (value >> 16) as u8;
    data[offset + 2] = (value >> 8) as u8;
    data[offset + 3] = value as u8;
}

/// Internet checksum (RFC 1071): one's complement of the one's complement sum.
fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0usize;
    while i + 1 < data.len() {
        sum += read_be16(data, i) as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

unsafe fn rx_frame(len: usize) -> &'static [u8] {
    core::slice::from_raw_parts(ptr::addr_of!(RX_FRAME) as *const u8, len)
}

unsafe fn tx_frame() -> &'static mut [u8] {
    core::slice::from_raw_parts_mut(ptr::addr_of_mut!(TX_FRAME) as *mut u8, FRAME_BUF_LEN)
}

// ---------- serial diagnostics ----------

unsafe fn print_ip(ip: [u8; 4]) {
    let mut i = 0usize;
    while i < 4 {
        if i != 0 {
            serial_putc(b'.');
        }
        serial_put_dec(ip[i] as u64);
        i += 1;
    }
}

unsafe fn print_mac(mac: &[u8; 6]) {
    let digits = b"0123456789ABCDEF";
    let mut i = 0usize;
    while i < 6 {
        if i != 0 {
            serial_putc(b':');
        }
        serial_putc(digits[(mac[i] >> 4) as usize]);
        serial_putc(digits[(mac[i] & 0xF) as usize]);
        i += 1;
    }
}

// ---------- link helpers ----------

unsafe fn send_eth(dst: &[u8; 6], ethertype: u16, payload: &[u8]) -> bool {
    let len = ETH_HDR_LEN + payload.len();
    if len > FRAME_BUF_LEN {
        return false;
    }
    let frame = tx_frame();
    let mut i = 0usize;
    while i < ETH_ALEN {
        frame[i] = dst[i];
        frame[ETH_ALEN + i] = OUR_MAC[i];
        i += 1;
    }
    write_be16(frame, 12, ethertype);
    frame[ETH_HDR_LEN..len].copy_from_slice(payload);
    let mut out_len = len;
    while out_len < 60 {
        frame[out_len] = 0;
        out_len += 1;
    }
    net_transmit(frame.as_ptr(), out_len) == 0
}

fn interrupts_enabled() -> bool {
    let flags: u64;
    unsafe {
        core::arch::asm!("pushfq", "pop {}", out(reg) flags);
    }
    flags & (1 << 9) != 0
}

/// Wait for one received frame, up to `timeout_ticks` PIT ticks (100 Hz).
/// Returns the frame length, or 0 on timeout. Uses `hlt` when interrupts are
/// enabled so QEMU's main loop can run the user-mode network backend.
unsafe fn wait_for_frame(timeout_ticks: u64) -> i32 {
    let start = time_uptime_ticks();
    let mut idle_spins: u64 = 0;
    loop {
        let n = net_receive(ptr::addr_of_mut!(RX_FRAME) as *mut u8, FRAME_BUF_LEN);
        if n > 0 {
            return n;
        }
        if time_uptime_ticks().wrapping_sub(start) >= timeout_ticks {
            return 0;
        }
        if interrupts_enabled() {
            core::arch::asm!("hlt", options(nomem, nostack));
        } else {
            // Safety valve for callers with interrupts masked.
            idle_spins += 1;
            if idle_spins > 20_000_000 {
                return 0;
            }
            core::hint::spin_loop();
        }
    }
}

// ---------- ARP ----------

unsafe fn arp_lookup(ip: [u8; 4]) -> Option<[u8; 6]> {
    let mut i = 0usize;
    while i < ARP_CACHE_LEN {
        if ARP_CACHE[i].valid && ARP_CACHE[i].ip == ip {
            return Some(ARP_CACHE[i].mac);
        }
        i += 1;
    }
    None
}

unsafe fn arp_store(ip: [u8; 4], mac: [u8; 6]) {
    let mut i = 0usize;
    while i < ARP_CACHE_LEN {
        if ARP_CACHE[i].valid && ARP_CACHE[i].ip == ip {
            ARP_CACHE[i].mac = mac;
            return;
        }
        i += 1;
    }
    i = 0;
    while i < ARP_CACHE_LEN {
        if !ARP_CACHE[i].valid {
            ARP_CACHE[i] = ArpEntry { ip, mac, valid: true };
            return;
        }
        i += 1;
    }
    let slot = ARP_NEXT % ARP_CACHE_LEN;
    ARP_CACHE[slot] = ArpEntry { ip, mac, valid: true };
    ARP_NEXT = (slot + 1) % ARP_CACHE_LEN;
}

unsafe fn arp_send(op: u16, dst_mac: &[u8; 6], target_mac: &[u8; 6], target_ip: [u8; 4]) -> bool {
    let mut packet = [0u8; 28];
    write_be16(&mut packet, 0, 1); // htype: Ethernet
    write_be16(&mut packet, 2, ETHERTYPE_IPV4); // ptype: IPv4
    packet[4] = ETH_ALEN as u8;
    packet[5] = 4;
    write_be16(&mut packet, 6, op);
    packet[8..14].copy_from_slice(&OUR_MAC);
    packet[14..18].copy_from_slice(&OUR_IP);
    packet[18..24].copy_from_slice(target_mac);
    packet[24..28].copy_from_slice(&target_ip);
    send_eth(dst_mac, ETHERTYPE_ARP, &packet)
}

unsafe fn arp_send_request(ip: [u8; 4]) {
    let broadcast = [0xFFu8; 6];
    let zero = [0u8; 6];
    let _ = arp_send(ARP_REQUEST, &broadcast, &zero, ip);
}

struct ArpView {
    op: u16,
    sha: [u8; 6],
    spa: [u8; 4],
    tpa: [u8; 4],
}

fn parse_arp(frame: &[u8]) -> Option<ArpView> {
    if frame.len() < ETH_HDR_LEN + 28 || read_be16(frame, 12) != ETHERTYPE_ARP {
        return None;
    }
    let a = ETH_HDR_LEN;
    if read_be16(frame, a) != 1
        || read_be16(frame, a + 2) != ETHERTYPE_IPV4
        || frame[a + 4] != ETH_ALEN as u8
        || frame[a + 5] != 4
    {
        return None;
    }
    let mut sha = [0u8; 6];
    let mut spa = [0u8; 4];
    let mut tpa = [0u8; 4];
    sha.copy_from_slice(&frame[a + 8..a + 14]);
    spa.copy_from_slice(&frame[a + 14..a + 18]);
    tpa.copy_from_slice(&frame[a + 24..a + 28]);
    Some(ArpView {
        op: read_be16(frame, a + 6),
        sha,
        spa,
        tpa,
    })
}

/// Handle an inbound ARP packet: answer requests for our IP and cache replies.
unsafe fn arp_handle(frame: &[u8]) -> bool {
    let arp = match parse_arp(frame) {
        Some(a) => a,
        None => return false,
    };
    if arp.tpa != OUR_IP {
        return true;
    }
    if arp.op == ARP_REQUEST {
        let _ = arp_send(ARP_REPLY, &arp.sha, &arp.sha, arp.spa);
    } else if arp.op == ARP_REPLY {
        arp_store(arp.spa, arp.sha);
    }
    true
}

unsafe fn arp_resolve(ip: [u8; 4]) -> Option<[u8; 6]> {
    if let Some(mac) = arp_lookup(ip) {
        return Some(mac);
    }
    let start = time_uptime_ticks();
    let mut last_request = start.wrapping_sub(TICKS_PER_SECOND);
    loop {
        let elapsed = time_uptime_ticks().wrapping_sub(start);
        if elapsed >= TICKS_PER_SECOND {
            return None;
        }
        if time_uptime_ticks().wrapping_sub(last_request) >= TICKS_PER_SECOND / 4 {
            arp_send_request(ip);
            last_request = time_uptime_ticks();
        }
        let n = wait_for_frame(TICKS_PER_SECOND / 20);
        if n > 0 {
            let frame = rx_frame(n as usize);
            let _ = arp_handle(frame);
            if let Some(mac) = arp_lookup(ip) {
                return Some(mac);
            }
        }
    }
}

// ---------- IPv4 / ICMP ----------

unsafe fn send_icmp_echo(dst_mac: &[u8; 6], dst_ip: [u8; 4], seq: u16) -> bool {
    let frame = tx_frame();
    let mut i = 0usize;
    while i < ETH_ALEN {
        frame[i] = dst_mac[i];
        frame[ETH_ALEN + i] = OUR_MAC[i];
        i += 1;
    }
    write_be16(frame, 12, ETHERTYPE_IPV4);

    let ip = ETH_HDR_LEN;
    let ihl = 20usize;
    let payload = b"CLONK-PING-PAYLOAD";
    let icmp_len = 8 + payload.len();
    let total_len = ihl + icmp_len;

    frame[ip] = 0x45; // version 4, IHL 5
    frame[ip + 1] = 0;
    write_be16(frame, ip + 2, total_len as u16);
    write_be16(frame, ip + 4, seq);
    write_be16(frame, ip + 6, 0x4000); // don't fragment
    frame[ip + 8] = 64; // TTL
    frame[ip + 9] = IP_PROTO_ICMP;
    write_be16(frame, ip + 10, 0);
    frame[ip + 12..ip + 16].copy_from_slice(&OUR_IP);
    frame[ip + 16..ip + 20].copy_from_slice(&dst_ip);
    let ip_sum = checksum(&frame[ip..ip + ihl]);
    write_be16(frame, ip + 10, ip_sum);

    let icmp = ip + ihl;
    frame[icmp] = ICMP_ECHO_REQUEST;
    frame[icmp + 1] = 0;
    write_be16(frame, icmp + 2, 0);
    write_be16(frame, icmp + 4, ICMP_ID);
    write_be16(frame, icmp + 6, seq);
    frame[icmp + 8..icmp + 8 + payload.len()].copy_from_slice(payload);
    let icmp_sum = checksum(&frame[icmp..icmp + icmp_len]);
    write_be16(frame, icmp + 2, icmp_sum);

    let len = ETH_HDR_LEN + total_len;
    net_transmit(frame.as_ptr(), len) == 0
}

unsafe fn icmp_reply_matches(frame: &[u8], src_ip: [u8; 4], seq: u16) -> bool {
    if frame.len() < ETH_HDR_LEN + 20 || read_be16(frame, 12) != ETHERTYPE_IPV4 {
        return false;
    }
    let ip = ETH_HDR_LEN;
    let version_ihl = frame[ip];
    if version_ihl >> 4 != 4 {
        return false;
    }
    let ihl = ((version_ihl & 0x0F) as usize) * 4;
    if ihl < 20 {
        return false;
    }
    let total_len = read_be16(frame, ip + 2) as usize;
    if total_len < ihl + 8 || ip + total_len > frame.len() {
        return false;
    }
    if frame[ip + 9] != IP_PROTO_ICMP {
        return false;
    }
    if frame[ip + 12..ip + 16] != src_ip || frame[ip + 16..ip + 20] != OUR_IP {
        return false;
    }
    let icmp = ip + ihl;
    frame[icmp] == ICMP_ECHO_REPLY
        && frame[icmp + 1] == 0
        && read_be16(frame, icmp + 4) == ICMP_ID
        && read_be16(frame, icmp + 6) == seq
}

// ---------- UDP / DHCP ----------

const BROADCAST_MAC: [u8; 6] = [0xFF; 6];
const BROADCAST_IP: [u8; 4] = [255, 255, 255, 255];
const DHCP_MIN_LEN: usize = 300;

unsafe fn send_udp(
    dst_mac: &[u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> bool {
    let frame = tx_frame();
    let ip = ETH_HDR_LEN;
    let udp = ip + 20;
    let total_len = 20 + 8 + payload.len();
    if ETH_HDR_LEN + total_len > FRAME_BUF_LEN {
        return false;
    }
    let mut i = 0usize;
    while i < ETH_ALEN {
        frame[i] = dst_mac[i];
        frame[ETH_ALEN + i] = OUR_MAC[i];
        i += 1;
    }
    write_be16(frame, 12, ETHERTYPE_IPV4);

    frame[ip] = 0x45;
    frame[ip + 1] = 0;
    write_be16(frame, ip + 2, total_len as u16);
    write_be16(frame, ip + 4, 0);
    write_be16(frame, ip + 6, 0x4000); // don't fragment
    frame[ip + 8] = 64;
    frame[ip + 9] = IP_PROTO_UDP;
    write_be16(frame, ip + 10, 0);
    frame[ip + 12..ip + 16].copy_from_slice(&src_ip);
    frame[ip + 16..ip + 20].copy_from_slice(&dst_ip);
    let ip_sum = checksum(&frame[ip..ip + 20]);
    write_be16(frame, ip + 10, ip_sum);

    write_be16(frame, udp, src_port);
    write_be16(frame, udp + 2, dst_port);
    write_be16(frame, udp + 4, (8 + payload.len()) as u16);
    write_be16(frame, udp + 6, 0); // checksum optional for IPv4
    frame[udp + 8..udp + 8 + payload.len()].copy_from_slice(payload);

    net_transmit(frame.as_ptr(), ETH_HDR_LEN + total_len) == 0
}

unsafe fn build_dhcp(
    buf: &mut [u8; DHCP_MIN_LEN],
    msg_type: u8,
    requested_ip: [u8; 4],
    server_id: [u8; 4],
) -> usize {
    buf.fill(0);
    buf[0] = 1; // BOOTREQUEST
    buf[1] = 1; // Ethernet
    buf[2] = ETH_ALEN as u8;
    buf[3] = 0;
    write_be32(buf, 4, DHCP_XID);
    write_be16(buf, 8, 0); // secs
    write_be16(buf, 10, 0x8000); // broadcast flag
    // ciaddr/yiaddr/siaddr/giaddr stay zero
    let mut i = 0usize;
    while i < ETH_ALEN {
        buf[28 + i] = OUR_MAC[i];
        i += 1;
    }
    buf[236] = 99;
    buf[237] = 130;
    buf[238] = 83;
    buf[239] = 99;

    let mut o = 240usize;
    buf[o] = DHCP_OPT_MSG_TYPE;
    buf[o + 1] = 1;
    buf[o + 2] = msg_type;
    o += 3;

    if msg_type == DHCP_REQUEST {
        buf[o] = DHCP_OPT_REQUESTED_IP;
        buf[o + 1] = 4;
        buf[o + 2..o + 6].copy_from_slice(&requested_ip);
        o += 6;
        buf[o] = DHCP_OPT_SERVER_ID;
        buf[o + 1] = 4;
        buf[o + 2..o + 6].copy_from_slice(&server_id);
        o += 6;
    }

    let hostname = b"clonk";
    buf[o] = 12;
    buf[o + 1] = hostname.len() as u8;
    buf[o + 2..o + 2 + hostname.len()].copy_from_slice(hostname);
    o += 2 + hostname.len();

    buf[o] = 55; // parameter request list
    buf[o + 1] = 3;
    buf[o + 2] = DHCP_OPT_SUBNET_MASK;
    buf[o + 3] = DHCP_OPT_ROUTER;
    buf[o + 4] = DHCP_OPT_DNS;
    o += 5;

    buf[o] = 255;
    o += 1;
    if o < DHCP_MIN_LEN {
        o = DHCP_MIN_LEN;
    }
    o
}

struct DhcpMsg {
    msg_type: u8,
    yiaddr: [u8; 4],
    server_id: [u8; 4],
    has_server: bool,
    mask: [u8; 4],
    has_mask: bool,
    router: [u8; 4],
    has_router: bool,
    dns: [u8; 4],
    has_dns: bool,
}

fn parse_dhcp(frame: &[u8]) -> Option<DhcpMsg> {
    if frame.len() < ETH_HDR_LEN + 20 + 8 + 240 || read_be16(frame, 12) != ETHERTYPE_IPV4 {
        return None;
    }
    let ip = ETH_HDR_LEN;
    let version_ihl = frame[ip];
    if version_ihl >> 4 != 4 {
        return None;
    }
    let ihl = ((version_ihl & 0x0F) as usize) * 4;
    if ihl < 20 || frame[ip + 9] != IP_PROTO_UDP {
        return None;
    }
    let udp = ip + ihl;
    if udp + 8 > frame.len()
        || read_be16(frame, udp) != DHCP_SERVER_PORT
        || read_be16(frame, udp + 2) != DHCP_CLIENT_PORT
    {
        return None;
    }
    let udp_len = read_be16(frame, udp + 4) as usize;
    if udp_len < 8 + 240 || udp + udp_len > frame.len() {
        return None;
    }
    let dhcp = udp + 8;
    if frame[dhcp] != 2 || read_be32(frame, dhcp + 4) != DHCP_XID {
        return None;
    }
    if frame[dhcp + 236] != 99
        || frame[dhcp + 237] != 130
        || frame[dhcp + 238] != 83
        || frame[dhcp + 239] != 99
    {
        return None;
    }

    let mut msg = DhcpMsg {
        msg_type: 0,
        yiaddr: [0; 4],
        server_id: [0; 4],
        has_server: false,
        mask: [0; 4],
        has_mask: false,
        router: [0; 4],
        has_router: false,
        dns: [0; 4],
        has_dns: false,
    };
    msg.yiaddr.copy_from_slice(&frame[dhcp + 16..dhcp + 20]);

    let end = dhcp + udp_len;
    let mut i = dhcp + 240;
    while i < end {
        let code = frame[i];
        if code == 255 {
            break;
        }
        if code == 0 {
            i += 1;
            continue;
        }
        if i + 2 > end {
            break;
        }
        let len = frame[i + 1] as usize;
        if i + 2 + len > end {
            break;
        }
        let value = &frame[i + 2..i + 2 + len];
        match code {
            DHCP_OPT_MSG_TYPE if len >= 1 => msg.msg_type = value[0],
            DHCP_OPT_SERVER_ID if len >= 4 => {
                msg.server_id.copy_from_slice(&value[..4]);
                msg.has_server = true;
            }
            DHCP_OPT_SUBNET_MASK if len >= 4 => {
                msg.mask.copy_from_slice(&value[..4]);
                msg.has_mask = true;
            }
            DHCP_OPT_ROUTER if len >= 4 => {
                msg.router.copy_from_slice(&value[..4]);
                msg.has_router = true;
            }
            DHCP_OPT_DNS if len >= 4 => {
                msg.dns.copy_from_slice(&value[..4]);
                msg.has_dns = true;
            }
            _ => {}
        }
        i += 2 + len;
    }
    if msg.msg_type == 0 {
        return None;
    }
    Some(msg)
}

unsafe fn dhcp_wait(want: u8, timeout_ticks: u64) -> Option<DhcpMsg> {
    let start = time_uptime_ticks();
    loop {
        if time_uptime_ticks().wrapping_sub(start) >= timeout_ticks {
            return None;
        }
        let n = wait_for_frame(TICKS_PER_SECOND / 10);
        if n <= 0 {
            continue;
        }
        let frame = rx_frame(n as usize);
        if arp_handle(frame) {
            continue;
        }
        if let Some(msg) = parse_dhcp(frame) {
            if msg.msg_type == want {
                return Some(msg);
            }
        }
    }
}

unsafe fn dhcp_exchange() -> Option<DhcpMsg> {
    let mut buf = [0u8; DHCP_MIN_LEN];
    let len = build_dhcp(&mut buf, DHCP_DISCOVER, [0; 4], [0; 4]);
    if !send_udp(
        &BROADCAST_MAC,
        [0; 4],
        BROADCAST_IP,
        DHCP_CLIENT_PORT,
        DHCP_SERVER_PORT,
        &buf[..len],
    ) {
        return None;
    }
    let offer = dhcp_wait(DHCP_OFFER, TICKS_PER_SECOND * 3)?;
    let server = if offer.has_server {
        offer.server_id
    } else {
        GATEWAY_IP
    };

    let len = build_dhcp(&mut buf, DHCP_REQUEST, offer.yiaddr, server);
    if !send_udp(
        &BROADCAST_MAC,
        [0; 4],
        BROADCAST_IP,
        DHCP_CLIENT_PORT,
        DHCP_SERVER_PORT,
        &buf[..len],
    ) {
        return None;
    }
    dhcp_wait(DHCP_ACK, TICKS_PER_SECOND * 3)
}

// ---------- DNS ----------

const DNS_PORT: u16 = 53;
const DNS_LOCAL_PORT: u16 = 49152;
const DNS_QUERY_ID: u16 = 0x434C;

fn build_dns_query(buf: &mut [u8; 512], name: &[u8]) -> Option<usize> {
    let mut o = 12usize;
    let mut start = 0usize;
    let mut labels = 0usize;
    let mut i = 0usize;
    loop {
        let c = if i < name.len() { name[i] } else { 0 };
        if c == b'.' || c == 0 {
            let len = i - start;
            if len == 0 || len > 63 {
                return None;
            }
            if o + 1 + len >= buf.len() {
                return None;
            }
            buf[o] = len as u8;
            buf[o + 1..o + 1 + len].copy_from_slice(&name[start..i]);
            o += 1 + len;
            labels += 1;
            start = i + 1;
            if c == 0 {
                break;
            }
        } else if o >= buf.len() {
            return None;
        }
        i += 1;
        if i > 253 {
            return None;
        }
    }
    if labels == 0 || o + 5 > buf.len() {
        return None;
    }
    buf[o] = 0;
    o += 1;
    write_be16(buf, o, 1); // QTYPE A
    write_be16(buf, o + 2, 1); // QCLASS IN
    o += 4;

    buf[0..12].fill(0);
    write_be16(buf, 0, DNS_QUERY_ID);
    write_be16(buf, 2, 0x0100); // recursion desired
    write_be16(buf, 4, 1); // one question
    Some(o)
}

fn dns_skip_name(frame: &[u8], mut i: usize) -> Option<usize> {
    loop {
        if i >= frame.len() {
            return None;
        }
        let len = frame[i];
        if len == 0 {
            return Some(i + 1);
        }
        if len & 0xC0 == 0xC0 {
            return if i + 2 <= frame.len() { Some(i + 2) } else { None };
        }
        i += 1 + len as usize;
    }
}

fn parse_dns_response(frame: &[u8], want_id: u16) -> Option<[u8; 4]> {
    if frame.len() < ETH_HDR_LEN + 20 + 8 + 12 || read_be16(frame, 12) != ETHERTYPE_IPV4 {
        return None;
    }
    let ip = ETH_HDR_LEN;
    let version_ihl = frame[ip];
    if version_ihl >> 4 != 4 {
        return None;
    }
    let ihl = ((version_ihl & 0x0F) as usize) * 4;
    if ihl < 20 || frame[ip + 9] != IP_PROTO_UDP {
        return None;
    }
    let udp = ip + ihl;
    if udp + 8 > frame.len()
        || read_be16(frame, udp) != DNS_PORT
        || read_be16(frame, udp + 2) != DNS_LOCAL_PORT
    {
        return None;
    }
    let udp_len = read_be16(frame, udp + 4) as usize;
    if udp_len < 8 + 12 || udp + udp_len > frame.len() {
        return None;
    }
    let dns = udp + 8;
    let end = udp + udp_len;
    if read_be16(frame, dns) != want_id {
        return None;
    }
    let flags = read_be16(frame, dns + 2);
    if flags & 0x8000 == 0 || flags & 0x000F != 0 {
        return None;
    }
    let questions = read_be16(frame, dns + 4) as usize;
    let answers = read_be16(frame, dns + 6) as usize;
    let mut i = dns + 12;
    let mut q = 0usize;
    while q < questions {
        i = dns_skip_name(frame, i)? + 4;
        q += 1;
    }
    let mut a = 0usize;
    while a < answers {
        i = dns_skip_name(frame, i)?;
        if i + 10 > end {
            return None;
        }
        let rr_type = read_be16(frame, i);
        let rr_class = read_be16(frame, i + 2);
        let rd_len = read_be16(frame, i + 8) as usize;
        i += 10;
        if i + rd_len > end {
            return None;
        }
        if rr_type == 1 && rr_class == 1 && rd_len == 4 {
            let mut addr = [0u8; 4];
            addr.copy_from_slice(&frame[i..i + 4]);
            return Some(addr);
        }
        i += rd_len;
        a += 1;
    }
    None
}

/// Resolve an A record through the configured DNS server. `name` is a
/// NUL-terminated C string. Prints the result to COM1 for diagnostics.
pub unsafe fn netstack_dns(name: *const u8) -> Option<[u8; 4]> {
    if !STACK_READY || name.is_null() {
        return None;
    }
    let mut name_len = 0usize;
    while *name.add(name_len) != 0 && name_len < 254 {
        name_len += 1;
    }
    if name_len == 0 || *name.add(name_len) != 0 {
        return None;
    }
    let name_slice = core::slice::from_raw_parts(name, name_len);
    let mut query = [0u8; 512];
    let qlen = match build_dns_query(&mut query, name_slice) {
        Some(n) => n,
        None => return None,
    };
    let dst_mac = arp_resolve(DNS_IP)?;
    serial_puts(b"NETSTACK: DNS query ");
    let mut i = 0usize;
    while i < name_len {
        serial_putc(name_slice[i]);
        i += 1;
    }
    serial_puts(b" via ");
    print_ip(DNS_IP);
    serial_putc(b'\n');
    if !send_udp(
        &dst_mac,
        OUR_IP,
        DNS_IP,
        DNS_LOCAL_PORT,
        DNS_PORT,
        &query[..qlen],
    ) {
        return None;
    }
    let start = time_uptime_ticks();
    while time_uptime_ticks().wrapping_sub(start) < TICKS_PER_SECOND * 3 {
        let n = wait_for_frame(TICKS_PER_SECOND / 10);
        if n <= 0 {
            continue;
        }
        let frame = rx_frame(n as usize);
        if arp_handle(frame) {
            continue;
        }
        if let Some(addr) = parse_dns_response(frame, DNS_QUERY_ID) {
            serial_puts(b"NETSTACK: DNS answer ");
            print_ip(addr);
            serial_putc(b'\n');
            return Some(addr);
        }
    }
    serial_puts(b"NETSTACK: DNS timeout\n");
    None
}

// ---------- TCP / HTTP ----------

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;
const TCP_WINDOW: u16 = 8192;
const HTTP_MAX_BODY: usize = 4096;

static mut HTTP_BODY: [u8; HTTP_MAX_BODY] = [0; HTTP_MAX_BODY];

fn checksum_pseudo(src: &[u8; 4], dst: &[u8; 4], proto: u8, seg: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    sum += read_be16(src, 0) as u32;
    sum += read_be16(src, 2) as u32;
    sum += read_be16(dst, 0) as u32;
    sum += read_be16(dst, 2) as u32;
    sum += proto as u32;
    sum += seg.len() as u32;
    let mut i = 0usize;
    while i + 1 < seg.len() {
        sum += read_be16(seg, i) as u32;
        i += 2;
    }
    if i < seg.len() {
        sum += (seg[i] as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

unsafe fn send_tcp(
    dst_mac: &[u8; 6],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) -> bool {
    let frame = tx_frame();
    let ip = ETH_HDR_LEN;
    let tcp = ip + 20;
    let options = if flags & TCP_SYN != 0 { 4usize } else { 0usize };
    let tcp_hdr = 20 + options;
    let total_len = 20 + tcp_hdr + payload.len();
    if ETH_HDR_LEN + total_len > FRAME_BUF_LEN {
        return false;
    }
    let mut i = 0usize;
    while i < ETH_ALEN {
        frame[i] = dst_mac[i];
        frame[ETH_ALEN + i] = OUR_MAC[i];
        i += 1;
    }
    write_be16(frame, 12, ETHERTYPE_IPV4);

    frame[ip] = 0x45;
    frame[ip + 1] = 0;
    write_be16(frame, ip + 2, total_len as u16);
    write_be16(frame, ip + 4, 0);
    write_be16(frame, ip + 6, 0x4000);
    frame[ip + 8] = 64;
    frame[ip + 9] = IP_PROTO_TCP;
    write_be16(frame, ip + 10, 0);
    frame[ip + 12..ip + 16].copy_from_slice(&OUR_IP);
    frame[ip + 16..ip + 20].copy_from_slice(&dst_ip);
    let ip_sum = checksum(&frame[ip..ip + 20]);
    write_be16(frame, ip + 10, ip_sum);

    write_be16(frame, tcp, src_port);
    write_be16(frame, tcp + 2, dst_port);
    write_be32(frame, tcp + 4, seq);
    write_be32(frame, tcp + 8, ack);
    frame[tcp + 12] = ((tcp_hdr / 4) << 4) as u8;
    frame[tcp + 13] = flags;
    write_be16(frame, tcp + 14, TCP_WINDOW);
    write_be16(frame, tcp + 16, 0);
    write_be16(frame, tcp + 18, 0);
    if options == 4 {
        frame[tcp + 20] = 2; // MSS
        frame[tcp + 21] = 4;
        write_be16(frame, tcp + 22, 1460);
    }
    frame[tcp + tcp_hdr..tcp + tcp_hdr + payload.len()].copy_from_slice(payload);
    let sum = checksum_pseudo(&OUR_IP, &dst_ip, IP_PROTO_TCP, &frame[tcp..tcp + tcp_hdr + payload.len()]);
    write_be16(frame, tcp + 16, sum);

    net_transmit(frame.as_ptr(), ETH_HDR_LEN + total_len) == 0
}

struct TcpSeg {
    src_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload_off: usize,
    payload_len: usize,
}

fn parse_tcp(frame: &[u8]) -> Option<TcpSeg> {
    if frame.len() < ETH_HDR_LEN + 20 || read_be16(frame, 12) != ETHERTYPE_IPV4 {
        return None;
    }
    let ip = ETH_HDR_LEN;
    let version_ihl = frame[ip];
    if version_ihl >> 4 != 4 || frame[ip + 9] != IP_PROTO_TCP {
        return None;
    }
    let ihl = ((version_ihl & 0x0F) as usize) * 4;
    if ihl < 20 {
        return None;
    }
    let total_len = read_be16(frame, ip + 2) as usize;
    if total_len < ihl + 20 || ip + total_len > frame.len() {
        return None;
    }
    let tcp = ip + ihl;
    let doff = ((frame[tcp + 12] >> 4) as usize) * 4;
    if doff < 20 || tcp + doff > ip + total_len {
        return None;
    }
    let mut src_ip = [0u8; 4];
    src_ip.copy_from_slice(&frame[ip + 12..ip + 16]);
    Some(TcpSeg {
        src_ip,
        src_port: read_be16(frame, tcp),
        dst_port: read_be16(frame, tcp + 2),
        seq: read_be32(frame, tcp + 4),
        ack: read_be32(frame, tcp + 8),
        flags: frame[tcp + 13],
        payload_off: tcp + doff,
        payload_len: ip + total_len - (tcp + doff),
    })
}

fn ip_in_subnet(ip: [u8; 4], net: [u8; 4], mask: [u8; 4]) -> bool {
    let mut i = 0usize;
    while i < 4 {
        if (ip[i] ^ net[i]) & mask[i] != 0 {
            return false;
        }
        i += 1;
    }
    true
}

unsafe fn tcp_next_hop(dst: [u8; 4]) -> Option<[u8; 6]> {
    if ip_in_subnet(dst, OUR_IP, NETMASK) {
        arp_resolve(dst)
    } else {
        match arp_resolve(GATEWAY_IP) {
            Some(mac) => Some(mac),
            None => arp_resolve(dst),
        }
    }
}

unsafe fn tcp_wait_synack(our_port: u16, their_port: u16, isn: u32) -> Option<(u32, [u8; 4])> {
    let start = time_uptime_ticks();
    while time_uptime_ticks().wrapping_sub(start) < TICKS_PER_SECOND * 3 {
        let n = wait_for_frame(TICKS_PER_SECOND / 10);
        if n <= 0 {
            continue;
        }
        let frame = rx_frame(n as usize);
        if arp_handle(frame) {
            continue;
        }
        if let Some(seg) = parse_tcp(frame) {
            if seg.src_port == their_port
                && seg.dst_port == our_port
                && seg.flags & (TCP_SYN | TCP_ACK) == (TCP_SYN | TCP_ACK)
                && seg.ack == isn.wrapping_add(1)
            {
                return Some((seg.seq.wrapping_add(1), seg.src_ip));
            }
        }
    }
    None
}

/// Minimal HTTP/1.0 GET over a hand-built TCP connection. Stores the response
/// body in an internal buffer and prints diagnostics to COM1. Returns the
/// number of body bytes received, or -1 on failure.
pub unsafe fn netstack_http_get(host: *const u8, path: *const u8) -> i32 {
    if !STACK_READY || host.is_null() || path.is_null() {
        return -1;
    }
    let host_ip = match netstack_dns(host) {
        Some(ip) => ip,
        None => return -1,
    };
    let dst_mac = match tcp_next_hop(host_ip) {
        Some(mac) => mac,
        None => return -1,
    };
    let tcp_id = (time_uptime_ticks() as u32).wrapping_mul(2654435761);
    let isn = tcp_id ^ 0x9E3779B9;
    let our_port = 40000u16.wrapping_add((tcp_id & 0x3FF) as u16);

    if !send_tcp(&dst_mac, host_ip, our_port, 80, isn, 0, TCP_SYN, &[]) {
        return -1;
    }
    let (mut peer_seq, peer_ip) = match tcp_wait_synack(our_port, 80, isn) {
        Some(v) => v,
        None => {
            serial_puts(b"NETSTACK: TCP connect timeout\n");
            return -1;
        }
    };
    let mut our_seq = isn.wrapping_add(1);
    let _ = send_tcp(&dst_mac, host_ip, our_port, 80, our_seq, peer_seq, TCP_ACK, &[]);
    serial_puts(b"NETSTACK: TCP connected\n");

    let mut request = [0u8; 256];
    let mut r = 0usize;
    for &b in b"GET " {
        request[r] = b;
        r += 1;
    }
    let mut i = 0usize;
    while *path.add(i) != 0 && i < 80 {
        request[r] = *path.add(i);
        r += 1;
        i += 1;
    }
    for &b in b" HTTP/1.0\r\nHost: " {
        request[r] = b;
        r += 1;
    }
    i = 0usize;
    while *host.add(i) != 0 && i < 80 {
        request[r] = *host.add(i);
        r += 1;
        i += 1;
    }
    for &b in b"\r\nUser-Agent: clonk/1.0\r\nConnection: close\r\n\r\n" {
        request[r] = b;
        r += 1;
    }
    if !send_tcp(
        &dst_mac,
        host_ip,
        our_port,
        80,
        our_seq,
        peer_seq,
        TCP_PSH | TCP_ACK,
        &request[..r],
    ) {
        return -1;
    }
    our_seq = our_seq.wrapping_add(r as u32);

    let mut body_len = 0usize;
    let start = time_uptime_ticks();
    while time_uptime_ticks().wrapping_sub(start) < TICKS_PER_SECOND * 10 {
        let n = wait_for_frame(TICKS_PER_SECOND / 10);
        if n <= 0 {
            continue;
        }
        let frame = rx_frame(n as usize);
        if arp_handle(frame) {
            continue;
        }
        let seg = match parse_tcp(frame) {
            Some(s) => s,
            None => continue,
        };
        if seg.src_port != 80 || seg.dst_port != our_port || seg.src_ip != peer_ip {
            continue;
        }
        if seg.seq != peer_seq {
            if seg.payload_len > 0 {
                let _ = send_tcp(&dst_mac, host_ip, our_port, 80, our_seq, peer_seq, TCP_ACK, &[]);
            }
            continue;
        }
        if seg.payload_len > 0 {
            let mut took = seg.payload_len;
            if body_len + took > HTTP_MAX_BODY {
                took = HTTP_MAX_BODY - body_len;
            }
            if took > 0 {
                HTTP_BODY[body_len..body_len + took]
                    .copy_from_slice(&frame[seg.payload_off..seg.payload_off + took]);
                body_len += took;
            }
            peer_seq = peer_seq.wrapping_add(seg.payload_len as u32);
            let _ = send_tcp(&dst_mac, host_ip, our_port, 80, our_seq, peer_seq, TCP_ACK, &[]);
        }
        if seg.flags & TCP_FIN != 0 {
            peer_seq = peer_seq.wrapping_add(1);
            let _ = send_tcp(
                &dst_mac,
                host_ip,
                our_port,
                80,
                our_seq,
                peer_seq,
                TCP_FIN | TCP_ACK,
                &[],
            );
            break;
        }
        if seg.flags & TCP_RST != 0 {
            break;
        }
    }

    serial_puts(b"NETSTACK: HTTP status ");
    let mut h = 0usize;
    while h < body_len && HTTP_BODY[h] != b'\r' && HTTP_BODY[h] != b'\n' {
        serial_putc(HTTP_BODY[h]);
        h += 1;
    }
    serial_putc(b'\n');
    serial_puts(b"NETSTACK: HTTP bytes=");
    serial_put_dec(body_len as u64);
    serial_putc(b'\n');
    body_len as i32
}

pub unsafe fn http_body() -> &'static [u8] {
    core::slice::from_raw_parts(ptr::addr_of!(HTTP_BODY) as *const u8, HTTP_MAX_BODY)
}

// ---------- public entry points ----------

/// Read the MAC, adopt the default IPv4 configuration and print it.
#[no_mangle]
pub unsafe extern "C" fn netstack_init() -> i32 {
    let mut info: NetInfo = core::mem::zeroed();
    if net_info(&mut info) != 0 || !info.present {
        serial_puts(b"NETSTACK: no network device\n");
        return -1;
    }
    OUR_MAC = info.mac;
    STACK_READY = true;
    serial_puts(b"NETSTACK: mac=");
    print_mac(&OUR_MAC);
    serial_puts(b" ip=");
    print_ip(OUR_IP);
    serial_puts(b" gw=");
    print_ip(GATEWAY_IP);
    serial_puts(b" mask=");
    print_ip(NETMASK);
    serial_putc(b'\n');
    0
}

unsafe fn arp_cache_clear() {
    let mut i = 0usize;
    while i < ARP_CACHE_LEN {
        ARP_CACHE[i].valid = false;
        i += 1;
    }
    ARP_NEXT = 0;
}

/// Run a DHCP DISCOVER/OFFER/REQUEST/ACK exchange and adopt the lease.
/// Returns 0 on success, -1 on failure/timeout.
#[no_mangle]
pub unsafe extern "C" fn netstack_dhcp() -> i32 {
    if !STACK_READY {
        serial_puts(b"NETSTACK: not initialized\n");
        return -1;
    }
    serial_puts(b"NETSTACK: DHCP discover\n");
    let ack = match dhcp_exchange() {
        Some(msg) => msg,
        None => {
            serial_puts(b"NETSTACK: DHCP failed\n");
            return -1;
        }
    };
    OUR_IP = ack.yiaddr;
    if ack.has_mask {
        NETMASK = ack.mask;
    }
    if ack.has_router {
        GATEWAY_IP = ack.router;
    }
    if ack.has_dns {
        DNS_IP = ack.dns;
    }
    arp_cache_clear();
    serial_puts(b"NETSTACK: DHCP ip=");
    print_ip(OUR_IP);
    serial_puts(b" mask=");
    print_ip(NETMASK);
    serial_puts(b" gw=");
    print_ip(GATEWAY_IP);
    serial_puts(b" dns=");
    print_ip(DNS_IP);
    serial_putc(b'\n');
    0
}

/// ICMP-ping `dst` `count` times. Returns the number of replies received.
#[no_mangle]
pub unsafe extern "C" fn netstack_ping(dst: [u8; 4], count: u32) -> u32 {
    if !STACK_READY {
        serial_puts(b"NETSTACK: not initialized\n");
        return 0;
    }
    let dst_mac = match arp_resolve(dst) {
        Some(mac) => mac,
        None => {
            serial_puts(b"NETSTACK: ARP failed for ");
            print_ip(dst);
            serial_putc(b'\n');
            return 0;
        }
    };
    serial_puts(b"NETSTACK: ping ");
    print_ip(dst);
    serial_puts(b" via ");
    print_mac(&dst_mac);
    serial_putc(b'\n');

    let mut received = 0u32;
    let mut seq = 1u16;
    while seq as u32 <= count {
        if send_icmp_echo(&dst_mac, dst, seq) {
            let start = time_uptime_ticks();
            loop {
                if time_uptime_ticks().wrapping_sub(start) >= TICKS_PER_SECOND {
                    break;
                }
                let n = wait_for_frame(TICKS_PER_SECOND / 20);
                if n <= 0 {
                    continue;
                }
                let frame = rx_frame(n as usize);
                if arp_handle(frame) {
                    continue;
                }
                if icmp_reply_matches(frame, dst, seq) {
                    received += 1;
                    serial_puts(b"NETSTACK: reply seq=");
                    serial_put_dec(seq as u64);
                    serial_putc(b'\n');
                    break;
                }
            }
        }
        seq += 1;
    }
    received
}

/// Current IPv4 configuration: (ip, gateway, netmask, dns, mac).
pub unsafe fn netstack_config() -> ([u8; 4], [u8; 4], [u8; 4], [u8; 4], [u8; 6]) {
    (OUR_IP, GATEWAY_IP, NETMASK, DNS_IP, OUR_MAC)
}

pub unsafe fn arp_cache_len() -> usize {
    ARP_CACHE_LEN
}

pub unsafe fn arp_cache_at(index: usize) -> Option<([u8; 4], [u8; 6])> {
    if index >= ARP_CACHE_LEN || !ARP_CACHE[index].valid {
        return None;
    }
    Some((ARP_CACHE[index].ip, ARP_CACHE[index].mac))
}
