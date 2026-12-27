// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! CI-RESTORE1: the cross-service bootstrap and link-flap scenarios, against the current services.
//!
//! Restores `services::network::sim::tests::{deterministic_network_bootstrap_flow_is_stable,
//! link_flap_dhcp_rebind_and_socket_recovery_is_deterministic}`, deleted with
//! `src/services/network/sim.rs`. tcpip_srv resolves routes through its production
//! `NetmgrIpcRouteResolver`; only the IPC transport is replaced, by a direct call into the real
//! netmgr_srv request handler.
//!
//! What the old scenarios counted and no service does any more: DHCP lease grants and renewals and
//! DNS upstream queries. dhcp_srv and dns_srv are strict stubs (doc/NETWORKING.md): they report
//! NoLease and NoAnswer, which is what is asserted here.

use std::cell::RefCell;
use std::rc::Rc;
use yarm_ipc_abi::dhcp_abi::{DhcpInterfaceConfig, DhcpRequest, DhcpStatus};
use yarm_ipc_abi::dns_abi::{DnsName, DnsQueryKind, DnsRequest, DnsStatus};
use yarm_ipc_abi::netmgr_abi::{
    Ipv4Address, Ipv4Route, NET_DEVICE_FLAG_BROADCAST, NetDevice, NetmgrRequest, NetmgrStatus,
};
use yarm_ipc_abi::socket_abi::{
    SOCKET_AF_INET, SOCKET_MAX_INLINE_DATA, SOCKET_PROTOCOL_UDP, SOCKET_TYPE_DGRAM, SocketEndpoint,
    SocketRequest, SocketStatus,
};
use yarm_ipc_abi::tcpip_abi::{Ipv4SendSpec, TcpipRequest, TcpipResponse, TcpipStatus};
use yarm_network_servers::dhcp::service::DhcpService;
use yarm_network_servers::dns::service::DnsService;
use yarm_network_servers::netmgr::service::NetmgrService;
use yarm_network_servers::socket::service::SocketService;
use yarm_network_servers::tcpip::netmgr_resolver::{
    NetmgrIpcExchangeError, NetmgrIpcRouteResolver, NetmgrIpcTransport,
};
use yarm_network_servers::tcpip::service::TcpipService;
use yarm_user_rt::ipc::Message;

const fn ip(a: u8, b: u8, c: u8, d: u8) -> u32 {
    u32::from_be_bytes([a, b, c, d])
}

const LOCAL: u32 = ip(192, 0, 2, 10);
const REMOTE: u32 = ip(203, 0, 113, 9);
const DEVICE: NetDevice = NetDevice {
    device_id: 7,
    owner_id: 9,
    generation: 3,
    mac: [2, 0, 0, 0, 0, 7],
    mtu: 1500,
    flags: NET_DEVICE_FLAG_BROADCAST,
    link_up: false,
};

/// netmgr_srv's wire handler, reached in-process instead of through IPC.
#[derive(Clone)]
struct Direct(Rc<RefCell<NetmgrService>>);

impl NetmgrIpcTransport for Direct {
    fn exchange(&mut self, request: &Message) -> Result<Message, NetmgrIpcExchangeError> {
        let response = self
            .0
            .borrow_mut()
            .handle_wire_request(request.opcode, request.as_slice());
        let payload = response
            .encode()
            .map_err(|_| NetmgrIpcExchangeError::Transport)?;
        Message::with_header(0, request.opcode, 0, None, &payload)
            .map_err(|_| NetmgrIpcExchangeError::Transport)
    }
}

struct Net {
    netmgr: Direct,
    tcpip: TcpipService<NetmgrIpcRouteResolver<Direct>>,
}

impl Net {
    /// netmgr with one external device (link down), its address and a default route.
    fn new() -> Self {
        let netmgr = Direct(Rc::new(RefCell::new(NetmgrService::new())));
        let net = Self {
            tcpip: TcpipService::new(NetmgrIpcRouteResolver::new(netmgr.clone())),
            netmgr,
        };
        net.manage(NetmgrRequest::RegisterDevice { device: DEVICE });
        net.manage(NetmgrRequest::AddIpv4Address {
            address: Ipv4Address {
                device_id: DEVICE.device_id,
                address: LOCAL,
                prefix_len: 24,
                generation: DEVICE.generation,
                owner_id: DEVICE.owner_id,
            },
        });
        net.manage(NetmgrRequest::AddRoute {
            route: Ipv4Route {
                route_id: 5,
                destination: 0,
                prefix_len: 0,
                gateway: ip(192, 0, 2, 1),
                device_id: DEVICE.device_id,
                metric: 0,
                generation: DEVICE.generation,
                owner_id: DEVICE.owner_id,
            },
        });
        net
    }

    fn manage(&self, request: NetmgrRequest) {
        let response = self.netmgr.0.borrow_mut().handle_request(request);
        assert_eq!(response.status, NetmgrStatus::Ok, "{request:?}");
    }

    fn link(&self, link_up: bool) {
        self.manage(NetmgrRequest::SetLinkState {
            device_id: DEVICE.device_id,
            owner_id: DEVICE.owner_id,
            generation: DEVICE.generation,
            link_up,
        });
    }

    fn send(&mut self, request_id: u64) -> TcpipResponse {
        self.tcpip.handle_request(TcpipRequest::PlanSendIpv4 {
            spec: Ipv4SendSpec {
                request_id,
                source: 0,
                destination: REMOTE,
                payload_len: 64,
                protocol: 17,
                ttl: 0,
                flags: 0,
            },
        })
    }

    /// (planned, failed) packets, from tcpip's own status.
    fn counters(&mut self) -> (u64, u64) {
        let status = self
            .tcpip
            .handle_request(TcpipRequest::GetStatus { request_id: 1000 });
        (status.planned_count, status.failed_count)
    }
}

fn socket(service: &mut SocketService, port: u16) -> u32 {
    let created = service.handle_request(SocketRequest::Create {
        domain: SOCKET_AF_INET,
        socket_type: SOCKET_TYPE_DGRAM,
        protocol: SOCKET_PROTOCOL_UDP,
    });
    assert_eq!(created.status, SocketStatus::Ok);
    let handle = created.handle;
    let bound = service.handle_request(SocketRequest::Bind {
        handle,
        endpoint: SocketEndpoint::loopback(port),
    });
    assert_eq!(bound.status, SocketStatus::Ok);
    handle
}

fn roundtrip(service: &mut SocketService, from: u32, to: u32, bytes: &[u8]) {
    let mut data = [0; SOCKET_MAX_INLINE_DATA];
    data[..bytes.len()].copy_from_slice(bytes);
    let sent = service.handle_request(SocketRequest::Send {
        handle: from,
        len: bytes.len() as u16,
        data,
    });
    assert_eq!(sent.status, SocketStatus::Ok);
    let received = service.handle_request(SocketRequest::Recv {
        handle: to,
        max_len: SOCKET_MAX_INLINE_DATA as u16,
    });
    assert_eq!(received.status, SocketStatus::Ok);
    assert_eq!(&received.data[..received.data_len as usize], bytes);
}

fn configured_dhcp() -> DhcpService {
    let mut dhcp = DhcpService::new();
    for request in [
        DhcpRequest::ConfigureInterface {
            request_id: 1,
            config: DhcpInterfaceConfig {
                device_id: DEVICE.device_id,
                owner_id: DEVICE.owner_id,
                generation: DEVICE.generation,
            },
        },
        DhcpRequest::Start { request_id: 2 },
    ] {
        assert_eq!(dhcp.handle_request(request).status, DhcpStatus::Ok);
    }
    dhcp
}

fn poll(dhcp: &mut DhcpService, request_id: u64) -> DhcpStatus {
    dhcp.handle_request(DhcpRequest::Poll {
        request_id,
        timeout_hint: 1,
    })
    .status
}

#[test]
fn network_bootstrap_flow_routes_only_after_link_up() {
    let mut net = Net::new();
    // Link bring-up precedes routing: before it the packet is refused, not planned.
    assert_eq!(net.send(1).status, TcpipStatus::LinkDown);
    net.link(true);
    let sent = net.send(2);
    assert_eq!(sent.status, TcpipStatus::Ok);
    assert_eq!(
        (sent.route_id, sent.device_id, sent.source, sent.next_hop),
        (5, DEVICE.device_id, LOCAL, ip(192, 0, 2, 1))
    );
    assert_eq!(net.counters(), (1, 1));

    assert_eq!(poll(&mut configured_dhcp(), 3), DhcpStatus::NoLease);

    let mut dns = DnsService::new();
    let configured = dns.handle_request(DnsRequest::ConfigureServer {
        request_id: 1,
        server_ipv4: ip(192, 0, 2, 53),
    });
    assert_eq!(configured.status, DnsStatus::Ok);
    let answer = dns.handle_request(DnsRequest::Query {
        request_id: 2,
        kind: DnsQueryKind::A,
        name: DnsName::new(b"example.test").expect("name"),
    });
    assert_eq!(answer.status, DnsStatus::NoAnswer);
    assert_eq!(dns.queries(), 1);

    let mut sockets = SocketService::new();
    let handle = socket(&mut sockets, 9001);
    assert_eq!(sockets.socket_count(), 1);
    let closed = sockets.handle_request(SocketRequest::Close { handle });
    assert_eq!(closed.status, SocketStatus::Ok);
    assert_eq!(sockets.socket_count(), 0);
}

#[test]
fn repeated_link_flaps_drop_then_recover_routes_and_keep_sockets() {
    let mut net = Net::new();
    net.link(true);
    let up = net.send(1);
    assert_eq!(up.status, TcpipStatus::Ok);

    let mut dhcp = configured_dhcp();
    let mut sockets = SocketService::new();
    let (server, client) = (socket(&mut sockets, 9001), socket(&mut sockets, 9002));
    let connected = sockets.handle_request(SocketRequest::Connect {
        handle: client,
        endpoint: SocketEndpoint::loopback(9001),
    });
    assert_eq!(connected.status, SocketStatus::Ok);
    roundtrip(&mut sockets, client, server, b"before");

    for flap in 0..3u64 {
        net.link(false);
        assert_eq!(net.send(10 + flap).status, TcpipStatus::LinkDown);
        // Loopback sockets do not depend on the external link.
        roundtrip(&mut sockets, client, server, b"during");
        assert_eq!(poll(&mut dhcp, 20 + flap), DhcpStatus::NoLease);
        net.link(true);
        let again = net.send(1);
        assert_eq!(again.status, TcpipStatus::Ok);
        assert_eq!(
            (
                again.route_id,
                again.device_id,
                again.source,
                again.next_hop
            ),
            (up.route_id, up.device_id, up.source, up.next_hop),
            "the same route comes back after flap {flap}"
        );
        assert_eq!(net.counters(), (2 + flap, 1 + flap));
    }
    roundtrip(&mut sockets, client, server, b"after");
    for handle in [client, server] {
        let closed = sockets.handle_request(SocketRequest::Close { handle });
        assert_eq!(closed.status, SocketStatus::Ok);
    }
    assert_eq!(sockets.socket_count(), 0);
}
