//! Minimal Ethernet protocol stack: ARP, IPv4 and ICMP echo.
//!
//! This sits on top of the e1000 link layer in [`crate::drivers::net`]. The
//! current guest configuration is the QEMU user-mode networking default
//! (10.0.2.15/24 via 10.0.2.2); DHCP is not implemented yet. The stack is
//! small on purpose: ARP resolution, IPv4 header construction/validation and
//! ICMP echo request/reply, which is enough to prove end-to-end connectivity.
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
const ICMP_ECHO_REPLY: u8 = 0;
const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_ID: u16 = 0x434C;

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

fn write_be16(data: &mut [u8], offset: usize, value: u16) {
    data[offset] = (value >> 8) as u8;
    data[offset + 1] = value as u8;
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

/// Current IPv4 configuration: (ip, gateway, netmask, mac).
pub unsafe fn netstack_config() -> ([u8; 4], [u8; 4], [u8; 4], [u8; 6]) {
    (OUR_IP, GATEWAY_IP, NETMASK, OUR_MAC)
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
