use super::*;
use super::crypto::{InviteBody, initiate_as, ticket_key, unix_now};
use super::dial::dial_with;
use super::host::pipe_ws_keepalive;

#[test]
fn codes_are_symmetric_and_typable() {
    let a = format!("{PUBLIC_KEY_PREFIX}{}", B64.encode([1u8; 32]));
    let b = format!("{PUBLIC_KEY_PREFIX}{}", B64.encode([2u8; 32]));
    let code = pairing_code(&a, &b);
    assert_eq!(code, pairing_code(&b, &a));
    assert_eq!(code.len(), 9);
    assert_ne!(code, pairing_code(&a, &a));
    assert_eq!(fingerprint(&a).len(), 24);
    assert!(peer_id(&a).starts_with("peer:"));
}

#[test]
fn invites_round_trip() {
    let body = InviteBody {
        v: 1,
        name: "Studio".into(),
        pk: format!("{PUBLIC_KEY_PREFIX}{}", B64.encode([7u8; 32])),
        eps: vec![("192.168.1.4".into(), 47430, "lan".into()), ("bad host!".into(), 1, "lan".into())],
        dev: Some("dev_123".into()),
        ps: Some(B64.encode([9u8; 16])),
    };
    let text = format!("{INVITE_PREFIX}{}", B64.encode(serde_json::to_vec(&body).unwrap()));
    let invite = parse_invite(&format!("  {text}\n")).unwrap();
    assert_eq!(invite.name, "Studio");
    assert_eq!(invite.endpoints.len(), 1);
    assert_eq!(invite.endpoints[0].kind, NetKind::Lan);
    assert_eq!(invite.nex_device_id.as_deref(), Some("dev_123"));
    assert_eq!(invite.pair_secret.as_deref(), Some(&[9u8; 16][..]));
    assert!(parse_invite("termany1.abc").is_err());
    assert!(parse_invite("codeany1.!!!").is_err());
}

#[test]
fn noise_sessions_carry_bytes_both_ways() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let initiator = snow::Builder::new(PATTERN_PAIRED.parse().unwrap()).generate_keypair().unwrap();
        let responder = snow::Builder::new(PATTERN_PAIRED.parse().unwrap()).generate_keypair().unwrap();
        let (a, b) = tokio::io::duplex(1 << 20);
        let server = tokio::spawn({
            let private = responder.private.clone();
            async move {
                let mut b = b;
                let prologue = prologue(MODE_PAIRED);
                let mut hs = snow::Builder::new(PATTERN_PAIRED.parse().unwrap())
                    .prologue(&prologue)
                    .local_private_key(&private)
                    .build_responder()
                    .unwrap();
                assert_eq!(b.read_u8().await.unwrap(), MODE_PAIRED);
                let mut buf = vec![0u8; MAX_FRAME];
                let first = read_frame(&mut b).await.unwrap();
                hs.read_message(&first, &mut buf).unwrap();
                let remote = hs.get_remote_static().unwrap().to_vec();
                let n = hs.write_message(&[], &mut buf).unwrap();
                write_frame(&mut b, &buf[..n]).await.unwrap();
                let mut stream = spawn_transport(b, hs.into_stateless_transport_mode().unwrap());
                let line = read_line(&mut stream).await.unwrap().unwrap();
                reply(&mut stream, json!({ "echo": line })).await.unwrap();
                let mut big = vec![0u8; 200_000];
                stream.read_exact(&mut big).await.unwrap();
                assert!(big.iter().all(|b| *b == 5));
                remote
            }
        });
        // `initiate` uses this process's identity; drive the client by hand
        // with the generated pair instead.
        let mut a = a;
        let prologue = prologue(MODE_PAIRED);
        let mut hs = snow::Builder::new(PATTERN_PAIRED.parse().unwrap())
            .prologue(&prologue)
            .local_private_key(&initiator.private)
            .remote_public_key(&responder.public)
            .build_initiator()
            .unwrap();
        let mut buf = vec![0u8; MAX_FRAME];
        a.write_u8(MODE_PAIRED).await.unwrap();
        let n = hs.write_message(&[], &mut buf).unwrap();
        write_frame(&mut a, &buf[..n]).await.unwrap();
        let msg = read_frame(&mut a).await.unwrap();
        hs.read_message(&msg, &mut buf).unwrap();
        let mut stream = spawn_transport(a, hs.into_stateless_transport_mode().unwrap());
        let answer = exchange(&mut stream, &json!({ "ping": true })).await.unwrap();
        assert_eq!(answer["echo"], "{\"ping\":true}");
        stream.write_all(&vec![5u8; 200_000]).await.unwrap();
        let remote = server.await.unwrap();
        assert_eq!(remote, initiator.public);
    });
}

#[test]
fn tickets_expire_and_belong_to_one_master() {
    let master = [4u8; 32];
    let mut ticket = vec![1u8; 16];
    ticket.extend_from_slice(&100u64.to_be_bytes());
    let key = ticket_key(&master, &ticket);
    assert_eq!(key, ticket_key(&master, &ticket));
    // Another device, or this one after a restart.
    assert_ne!(key, ticket_key(&[5u8; 32], &ticket));
    // A later expiry written into the ticket is another ticket.
    let mut longer = ticket.clone();
    longer[23] ^= 1;
    assert_ne!(key, ticket_key(&master, &longer));
    // Signed out, no ticket is taken at all.
    assert!(redeem_ticket(&ticket).is_err());
}

#[test]
fn the_faster_way_wins_and_direct_wins_ties() {
    use crate::remote::direct_wins;
    assert!(direct_wins(Some(3), Some(180)));
    assert!(direct_wins(Some(120), Some(100)));
    assert!(direct_wins(Some(40), None));
    // A tailnet that goes around the world loses to the relay.
    assert!(!direct_wins(Some(400), Some(120)));
    assert!(!direct_wins(None, Some(120)));
    assert!(!direct_wins(None, None));
}

/// A device of the account that is not paired, over the real listener:
/// `cargo test peer::tests::listener_serves_account -- --ignored --test-threads=1`
#[test]
#[ignore]
fn listener_serves_account_devices_by_ticket() {
    let home = std::env::temp_dir().join(format!("codey-account-test-{}", std::process::id()));
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    // SAFETY: an ignored test run on its own, before any thread reads them.
    unsafe {
        std::env::set_var("CODEY_HOME", &home);
        std::env::set_var("CODEY_PEER_PORT", port.to_string());
    }
    let _inbox = crate::sync::start(&[]);
    start();
    set_share(true);
    let rt = agl_bridge::runtime();
    rt.block_on(async {
        for _ in 0..50 {
            if self::port().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(self::port(), Some(port));
        let dial = || TcpStream::connect(("127.0.0.1", port));
        // What the relay's stream is to the listener: a loopback connection.
        let ask = || async {
            let mut s = initiate(dial().await.unwrap(), MODE_TICKET, None, None).await.unwrap();
            exchange(&mut s, &json!({ "direct": true })).await
        };
        let parts = |answer: &Value| {
            let ticket = B64.decode(answer["ticket"].as_str().unwrap()).unwrap();
            let key: [u8; 32] = B64.decode(answer["key"].as_str().unwrap()).unwrap().try_into().unwrap();
            (ticket, key)
        };

        // Signed out there is no account to be a device of.
        assert!(ask().await.is_err());

        crate::remote::set_test_account(true);
        let answer = ask().await.unwrap();
        let (ticket, key) = parts(&answer);
        assert_eq!(ticket.len(), TICKET_LEN);
        assert_eq!(answer["ttl"], TICKET_TTL.as_secs());
        let endpoints: Vec<Endpoint> = serde_json::from_value(answer["endpoints"].clone()).unwrap();
        assert!(endpoints.iter().all(|e| e.port == port));

        // The ticket gets a ping answered, and a service.
        let mut s = initiate_account(dial().await.unwrap(), &ticket, &key).await.unwrap();
        let pong = exchange(&mut s, &json!({ "ping": true })).await.unwrap();
        assert_eq!(pong["share"], true);
        let mut s = initiate_account(dial().await.unwrap(), &ticket, &key).await.unwrap();
        exchange(&mut s, &json!({ "service": "codeany" })).await.unwrap();
        let (mut ws, _) = tokio_tungstenite::client_async("ws://account/codeany", s).await.unwrap();
        let msg = agl::protocol::WireMsg::Request { id: "1".into(), method: "threads.list".into(), params: json!({}) }.to_json();
        ws.send(Message::Text(msg.into())).await.unwrap();
        let Some(Ok(Message::Text(reply))) = ws.next().await else { panic!("no reply") };
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["result"], json!([]));

        // Not without the key, nor with a ticket made to last longer.
        assert!(initiate_account(dial().await.unwrap(), &ticket, &[0u8; 32]).await.is_err());
        let mut longer = ticket.clone();
        longer[16] = 0x7f;
        assert!(initiate_account(dial().await.unwrap(), &longer, &key).await.is_err());
        // A ticket that ran out.
        let mut old = ticket[..16].to_vec();
        old.extend_from_slice(&(unix_now() - 1).to_be_bytes());
        let old_key = ticket_key(&STATE.lock().unwrap().ticket_master, &old);
        assert!(initiate_account(dial().await.unwrap(), &old, &old_key).await.is_err());

        // Only end-to-end encrypted devices: no tickets, old or new.
        STATE.lock().unwrap().file.strict = true;
        assert!(ask().await.is_err());
        assert!(initiate_account(dial().await.unwrap(), &ticket, &key).await.is_err());
        STATE.lock().unwrap().file.strict = false;
        assert!(initiate_account(dial().await.unwrap(), &ticket, &key).await.is_ok());

        // Leaving the account voids what was handed out.
        reset_tickets();
        assert!(initiate_account(dial().await.unwrap(), &ticket, &key).await.is_err());
        let (ticket, key) = parts(&ask().await.unwrap());
        assert!(initiate_account(dial().await.unwrap(), &ticket, &key).await.is_ok());
        crate::remote::set_test_account(false);
        assert!(initiate_account(dial().await.unwrap(), &ticket, &key).await.is_err());
    });
    let _ = std::fs::remove_dir_all(&home);
}

/// The real listener, end to end, in a throwaway home:
/// `cargo test peer::tests::listener -- --ignored --test-threads=1`
#[test]
#[ignore]
fn listener_pairs_and_serves_threads() {
    let home = std::env::temp_dir().join(format!("codey-peer-test-{}", std::process::id()));
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    // SAFETY: an ignored test run on its own, before any thread reads them.
    unsafe {
        std::env::set_var("CODEY_HOME", &home);
        std::env::remove_var("CODEY_PEER_PORT");
    }
    save_port(std::num::NonZeroU16::new(port)).unwrap();
    let mut inbox = crate::sync::start(&[]);
    start();
    let rt = agl_bridge::runtime();
    rt.block_on(async {
        for _ in 0..50 {
            if self::port().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(self::port(), Some(port));
        // No code copied yet: nobody may ask to connect.
        assert!(parse_invite(&invite()).unwrap().pair_secret.is_none());
        let host = parse_invite(&new_invite()).unwrap();
        let host_key = parse_public_key(&host.public_key).unwrap();

        // A device of our own making asks to connect.
        let me = snow::Builder::new(PATTERN_PAIRED.parse().unwrap()).generate_keypair().unwrap();
        let my_key = key_text(&me.public);
        let my_invite = format!(
            "{INVITE_PREFIX}{}",
            B64.encode(serde_json::to_vec(&InviteBody {
                v: 1,
                name: "Laptop".into(),
                pk: my_key.clone(),
                eps: vec![],
                dev: None,
                ps: Some(B64.encode([3u8; 16])),
            }).unwrap())
        );
        let dial = || TcpStream::connect(("127.0.0.1", port));
        // A wrong secret gets nowhere.
        let wrong = initiate_as(dial().await.unwrap(), MODE_REQUEST, &me.private, Some(&host_key), Some(pairing_psk(&[1u8; 16]))).await;
        if let Ok(mut s) = wrong {
            assert!(exchange(&mut s, &json!({ "pair": { "name": "x", "invite": my_invite } })).await.is_err());
        }
        let psk = pairing_psk(host.pair_secret.as_ref().unwrap());
        let mut s = initiate_as(dial().await.unwrap(), MODE_REQUEST, &me.private, Some(&host_key), Some(psk)).await.unwrap();
        exchange(&mut s, &json!({ "pair": { "name": "Laptop", "invite": my_invite } })).await.unwrap();
        assert_eq!(requests().len(), 1);

        // Not trusted until someone here accepts it.
        let mut s = initiate_as(dial().await.unwrap(), MODE_PAIRED, &me.private, Some(&host_key), None).await.unwrap();
        assert!(exchange(&mut s, &json!({ "check": true })).await.is_err());
        assert_eq!(requests()[0].code(), pairing_code(&host.public_key, &my_key));
        assert!(accept("nexpk1.someone-else").is_none());
        assert_eq!(accept(&my_key).as_deref(), Some("Laptop"));
        assert!(requests().is_empty());
        assert!(find(&peer_id(&my_key)).is_some());

        let mut s = initiate_as(dial().await.unwrap(), MODE_PAIRED, &me.private, Some(&host_key), None).await.unwrap();
        let answer = exchange(&mut s, &json!({ "ping": true })).await.unwrap();
        assert_eq!(answer["ok"], true);

        // Sharing off: no services.
        set_share(false);
        let mut s = initiate_as(dial().await.unwrap(), MODE_PAIRED, &me.private, Some(&host_key), None).await.unwrap();
        assert!(exchange(&mut s, &json!({ "service": "codeany" })).await.is_err());

        // Sharing on: the thread service, over the encrypted link.
        set_share(true);
        let mut s = initiate_as(dial().await.unwrap(), MODE_PAIRED, &me.private, Some(&host_key), None).await.unwrap();
        exchange(&mut s, &json!({ "service": "codeany" })).await.unwrap();
        let (mut ws, _) = tokio_tungstenite::client_async("ws://peer/codeany", s).await.unwrap();
        let mut thread = crate::threads::Thread::new(Some("/tmp/x".into()), "claude".into(), "full".into());
        thread.machine = Some("someone".into());
        thread.items.push(crate::threads::ChatItem::Assistant("hello".into()));
        for (id, method, params) in [
            ("1", "threads.list", json!({})),
            ("2", "threads.put", json!({ "thread": thread })),
            ("3", "threads.list", json!({})),
        ] {
            let msg = agl::protocol::WireMsg::Request { id: id.into(), method: method.into(), params }.to_json();
            ws.send(Message::Text(msg.into())).await.unwrap();
            let Some(Ok(Message::Text(reply))) = ws.next().await else { panic!("no reply") };
            let reply: Value = serde_json::from_str(&reply).unwrap();
            assert_eq!(reply["id"], id);
            assert!(reply.get("error").is_none(), "{reply}");
            if id == "1" {
                assert_eq!(reply["result"], json!([]));
            }
            if id == "3" {
                assert_eq!(reply["result"][0]["id"], thread.id);
            }
        }
        match inbox.next().await {
            Some(crate::sync::Incoming::Put(put)) => {
                assert_eq!(put.id, thread.id);
                assert!(put.machine.is_none());
            }
            _ => panic!("expected the thread to arrive"),
        }

        let project = home.join("repo");
        std::fs::create_dir_all(&project).unwrap();
        for args in [
            &["init", "-b", "main"][..],
            &["-c", "user.email=test@example.com", "-c", "user.name=Test", "commit", "--allow-empty", "-m", "initial"],
            &["branch", "feature"],
        ] {
            let output = crate::command("git").args(args).current_dir(&project).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }
        let git_call = |id: &str, method: &str, params: Value| {
            agl::protocol::WireMsg::Request { id: id.into(), method: method.into(), params }.to_json()
        };
        let msg = git_call("4", "git.project", json!({ "path": project }));
        ws.send(Message::Text(msg.into())).await.unwrap();
        let Some(Ok(Message::Text(reply))) = ws.next().await else { panic!("no Git project reply") };
        let reply: Value = serde_json::from_str(&reply).unwrap();
        let git: crate::git::ProjectGit = serde_json::from_value(reply["result"].clone()).unwrap();
        assert_eq!(git.branches, ["feature", "main"]);
        let id = 42;
        let worktree = crate::threads::Worktree::from_project(&git, id, "Remote checkout");
        for (request, method, params) in [
            ("5", "git.prepare", json!({
                "id": id, "path": project, "branch": "feature", "worktree": worktree,
            })),
            ("6", "threads.delete", json!({ "id": id, "checkout": (&project, &worktree) })),
        ] {
            let msg = git_call(request, method, params);
            ws.send(Message::Text(msg.into())).await.unwrap();
            let Some(Ok(Message::Text(reply))) = ws.next().await else { panic!("no Git checkout reply") };
            let reply: Value = serde_json::from_str(&reply).unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            if request == "5" {
                let cwd = std::path::Path::new(reply["result"]["cwd"].as_str().unwrap());
                assert_eq!(cwd.canonicalize().unwrap(), worktree.path.canonicalize().unwrap());
            }
        }
        assert!(!worktree.path.exists());

        // A stranger's key is refused.
        let other = snow::Builder::new(PATTERN_PAIRED.parse().unwrap()).generate_keypair().unwrap();
        let mut s = initiate_as(dial().await.unwrap(), MODE_PAIRED, &other.private, Some(&host_key), None).await.unwrap();
        assert!(exchange(&mut s, &json!({ "ping": true })).await.is_err());

        // The authorization code is not handed out on the LAN side… but
        // loopback is the relay's way in, so it is here.
        let mut s = initiate_as(dial().await.unwrap(), MODE_INVITE, &[], None, None).await.unwrap();
        let answer = exchange(&mut s, &json!({ "invite": true })).await.unwrap();
        assert!(answer["invite"].as_str().unwrap().starts_with(INVITE_PREFIX));

        remove(&my_key);
        assert!(find(&peer_id(&my_key)).is_none());
    });
    let _ = std::fs::remove_dir_all(home);
}

/// A TUN-mode proxy accepts a connection to any address and then says
/// nothing; the address that really answers must still win.
#[test]
fn a_silent_address_does_not_win_the_race() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let real = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = |l: &TcpListener| Endpoint {
            host: "127.0.0.1".into(),
            port: l.local_addr().unwrap().port(),
            kind: NetKind::Lan,
        };
        let endpoints = vec![endpoint(&silent), endpoint(&real)];
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = silent.accept().await {
                held.push(socket);
            }
        });
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = real.accept().await {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let _ = socket.write_all(b"!").await;
            }
        });
        let talk = |mut socket: TcpStream| async move {
            let mut byte = [0u8; 1];
            tokio::time::timeout(Duration::from_secs(2), socket.read_exact(&mut byte))
                .await
                .map_err(|_| anyhow!("timed out"))??;
            anyhow::Ok(byte[0])
        };
        let (answer, used) = dial_with(&endpoints, talk).await.unwrap();
        assert_eq!(answer, b'!');
        assert_eq!(used, endpoints[1]);
    });
}

#[test]
fn transport_closes_underlying_socket_when_app_drops() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let (client_io, mut server_io) = tokio::io::duplex(16 * 1024);
        let psk = [7u8; 32];
        let server_task = tokio::spawn(async move {
            let mut hs = snow::Builder::new(PATTERN_ACCOUNT.parse().unwrap())
                .psk(0, &psk)
                .build_responder()
                .unwrap();
            let mut buf = vec![0u8; MAX_FRAME];
            let first = read_frame(&mut server_io).await.unwrap();
            hs.read_message(&first, &mut buf).unwrap();
            let n = hs.write_message(&[], &mut buf).unwrap();
            write_frame(&mut server_io, &buf[..n]).await.unwrap();
            let _transport = hs.into_stateless_transport_mode().unwrap();
            // Keep reading without ever closing the server write half:
            // dropping the client `app` stream must still close `client_io`
            // instead of leaving a detached reader task holding it open.
            let mut sink = [0u8; 64];
            tokio::time::timeout(Duration::from_secs(2), server_io.read(&mut sink))
                .await
                .expect("underlying socket should close promptly after app drops")
        });

        let mut hs = snow::Builder::new(PATTERN_ACCOUNT.parse().unwrap())
            .psk(0, &psk)
            .build_initiator()
            .unwrap();
        let mut client_io = client_io;
        let mut buf = vec![0u8; MAX_FRAME];
        let n = hs.write_message(&[], &mut buf).unwrap();
        write_frame(&mut client_io, &buf[..n]).await.unwrap();
        let reply = read_frame(&mut client_io).await.unwrap();
        hs.read_message(&reply, &mut buf).unwrap();
        let app = spawn_transport(client_io, hs.into_stateless_transport_mode().unwrap());
        drop(app);

        let read = server_task.await.unwrap().unwrap();
        assert_eq!(read, 0);
    });
}

#[test]
fn pipe_ws_keepalive_closes_silent_remote_and_local() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let (remote_client_io, remote_server_io) = tokio::io::duplex(16 * 1024);
        let (local_client_io, local_server_io) = tokio::io::duplex(16 * 1024);

        let (remote_ws, local_ws) = tokio::join!(
            async {
                let (server, client) = tokio::join!(
                    tokio_tungstenite::accept_async(remote_server_io),
                    tokio_tungstenite::client_async("ws://remote/", remote_client_io),
                );
                (server.unwrap(), client.unwrap().0)
            },
            async {
                let (server, client) = tokio::join!(
                    tokio_tungstenite::accept_async(local_server_io),
                    tokio_tungstenite::client_async("ws://local/", local_client_io),
                );
                (server.unwrap(), client.unwrap().0)
            }
        );
        // Keep the remote client handle alive without polling it (simulating
        // a half-open / frozen remote peer that never replies to pings).
        let _silent_remote_client = remote_ws.1;
        let mut local_service = local_ws.0;

        let pipe_task = tokio::spawn(pipe_ws_keepalive(
            remote_ws.0,
            local_ws.1,
            Duration::from_millis(40),
            Duration::from_millis(120),
        ));

        tokio::time::timeout(Duration::from_secs(2), pipe_task)
            .await
            .expect("keepalive should close a silent remote tunnel")
            .unwrap();

        // The local service socket must also see Close / EOF promptly.
        let next = tokio::time::timeout(Duration::from_secs(1), local_service.next())
            .await
            .expect("local service socket should close");
        assert!(matches!(next, None | Some(Ok(Message::Close(_))) | Some(Err(_))));
    });
}

#[test]
fn peer_state_manages_strict_mode_tickets_direct_status_and_invites_in_isolation() {
    let mut state = PeerState::new_in_memory();
    assert!(state.peers().is_empty());
    assert!(!state.strict());
    // Strict mode cannot be enabled with zero verified peers.
    state.set_strict_in_memory(true);
    assert!(!state.strict());

    let pk = format!("{PUBLIC_KEY_PREFIX}{}", B64.encode([42u8; 32]));
    state.file.peers.push(Peer {
        public_key: pk.clone(),
        name: "Studio".into(),
        endpoints: Vec::new(),
        nex_device_id: Some("dev_studio".into()),
        added_at: 1,
        pending: false,
        alias: None,
    });
    assert!(state.find_verified(&peer_id(&pk)).is_some());
    assert!(state.find_verified("dev_studio").is_some());

    state.set_strict_in_memory(true);
    assert!(state.strict());

    state.record_direct(
        pk.clone(),
        DirectStatus {
            rtt_ms: Some(4),
            endpoint: None,
            note: None,
            share: true,
            at: Instant::now(),
        },
    );
    state.record_direct(
        "dev_unpaired".into(),
        DirectStatus {
            rtt_ms: Some(12),
            endpoint: None,
            note: None,
            share: true,
            at: Instant::now(),
        },
    );
    state.reset_tickets();
    // Paired direct status survives ticket reset; unpaired account entries are cleared.
    assert!(state.direct_status(&pk).is_some());
    assert!(state.direct_status("dev_unpaired").is_none());

    state.issue_invite_secret(vec![9u8; 16], Duration::from_secs(60));
    assert_eq!(state.active_invite_secret().as_deref(), Some(&[9u8; 16][..]));
    state.issue_invite_secret(vec![8u8; 16], Duration::ZERO);
    assert!(state.active_invite_secret().is_none());
}
