//! The pipe of "Listen with friends". Everybody connects outwards to it: one app opens a room, others join it
//! by its code, and bytes go between the host and each friend. What they say it does not read or keep.
//!
//! Text messages are for the pipe itself, binary ones are passed on:
//! - first `{"open":true}` or `{"join":"K7P2MX"}`; the answer is `{"code":…,"token":…}`, `{"in":n}` or `{"no":why}`
//! - the host hears `{"came":n}` and `{"left":n}`
//! - a host that lost its connection comes back with `{"open":true,"code":…,"token":…}` and hears `"here":[n…]`, too;
//!   the others hear `{"new":true}`. After a restart of the pipe this opens the same room again
//! - a friend says `{"in":true}` once it takes part: only such a one can become the host
//! - when the host stays away, the friend who is there longest hears `{"host":true,"code":…,"token":…,"here":[n…]}`,
//!   and the others `{"new":true}`
//! - the host says `{"out":n}` to put somebody out, which gives the room another code, `{"code":…}`; `{"end":true}`
//!   ends the room, and `{"go":true}` leaves it to the next
//!
//! Whoever opens a room's address in a browser gets a small page with its code.
//! - friend to host: the host gets the friend's number (2 bytes, big end first) before the bytes
//! - host to friends: the number of one, or 0 for all, before the bytes; they get the bytes alone

use std::{
    collections::{BTreeMap, HashMap},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::mpsc::{Receiver, Sender, channel},
    time::{interval, timeout},
};
use tokio_tungstenite::tungstenite::{
    Message,
    handshake::server::{Request, Response},
    protocol::WebSocketConfig,
};

/// 0 to 9 and the letters without I, L and O.
const LETTERS: &[u8; 33] = b"0123456789ABCDEFGHJKMNPQRSTUVWXYZ";
const CODE: usize = 6;
const TOKEN: usize = 24;

#[derive(Clone, Copy)]
struct Limits {
    people: usize,
    in_room: usize,
    message: usize,
    /// Messages a second, and how many may come at once.
    pace: (f64, f64),
    /// From one address in a minute, and how often it may bring back a room that the pipe does not know.
    wrong_codes: usize,
    hello: Duration,
    silent: Duration,
    /// How long a room waits for its host before a friend becomes that, and when nobody is there.
    host_away: Duration,
    empty: Duration,
}

const LIMITS: Limits = Limits {
    people: 5000,
    in_room: 20,
    message: 64 << 10,
    pace: (5.0, 20.0),
    wrong_codes: 10,
    hello: Duration::from_secs(10),
    silent: Duration::from_secs(75),
    host_away: Duration::from_secs(30),
    empty: Duration::from_secs(600),
};

struct Friend {
    to: Sender<Message>,
    takes_part: bool,
}

struct Room {
    code: String,
    /// Who may come back as the host.
    token: String,
    /// The host's number, and the way to it while it is there.
    host: (u16, Option<Sender<Message>>),
    /// When the host went.
    away: Instant,
    /// By number, so the first is the one who is there longest.
    friends: BTreeMap<u16, Friend>,
    last: u16,
}

impl Room {
    fn here(&self) -> Vec<u16> {
        self.friends.keys().copied().collect()
    }

    fn tell_host(&self, what: Value) {
        if let Some(h) = &self.host.1 {
            let _ = h.try_send(text(what));
        }
    }
}

#[derive(Default)]
struct All {
    people: usize,
    rooms: HashMap<u64, Room>,
    codes: HashMap<String, u64>,
    ids: u64,
    wrong: HashMap<IpAddr, Vec<Instant>>,
}

impl All {
    fn new_code(&self) -> String {
        loop {
            let c = random(CODE);
            if !self.codes.contains_key(&c) {
                return c;
            }
        }
    }

    fn open(&mut self, code: String, token: String, host: &Sender<Message>) -> (Seat, Value) {
        self.ids += 1;
        let answer = json!({ "code": code, "token": token, "here": [] });
        self.codes.insert(code.clone(), self.ids);
        let host = (0, Some(host.clone()));
        let room = Room { code, token, host, away: Instant::now(), friends: BTreeMap::new(), last: 0 };
        self.rooms.insert(self.ids, room);
        (Seat { room: self.ids, number: 0 }, answer)
    }

    fn end(&mut self, id: u64) {
        if let Some(room) = self.rooms.remove(&id) {
            self.codes.remove(&room.code);
        }
    }

    /// Gives a room without its host to the next friend. `false` when nobody can take it.
    fn hand_over(&mut self, id: u64) -> bool {
        let Some(room) = self.rooms.get_mut(&id) else { return false };
        while let Some(n) = room.friends.iter().find(|f| f.1.takes_part).map(|f| *f.0) {
            let next = room.friends.remove(&n).expect("it was just found").to;
            room.token = random(TOKEN);
            let word = json!({ "host": true, "code": room.code, "token": room.token, "here": room.here() });
            if next.try_send(text(word)).is_err() {
                continue;
            }
            room.host = (n, Some(next));
            room.friends.retain(|_, f| f.to.try_send(text(json!({ "new": true }))).is_ok());
            return true;
        }
        false
    }

    /// Looks after the rooms whose host is away.
    fn tidy(&mut self, limits: &Limits) {
        let away: Vec<u64> = self.rooms.iter().filter(|r| r.1.host.1.is_none()).map(|r| *r.0).collect();
        for id in away {
            let since = self.rooms[&id].away.elapsed();
            if since > limits.host_away && !self.hand_over(id) && since > limits.empty {
                self.end(id);
            }
        }
    }
}

type Shared = Arc<Mutex<All>>;

/// Who somebody is in a room.
struct Seat {
    room: u64,
    number: u16,
}

fn random(long: usize) -> String {
    let mut s = String::new();
    while s.len() < long {
        let mut b = [0u8];
        getrandom::fill(&mut b).expect("the system's random numbers");
        // Above the last whole round some letters would come more often.
        if b[0] < 231 {
            s.push(LETTERS[b[0] as usize % LETTERS.len()] as char);
        }
    }
    s
}

/// What a message takes of the pace: the longest as much as four.
fn cost(long: usize) -> f64 {
    (long as f64 / f64::from(16 << 10)).max(1.0)
}

fn text(what: Value) -> Message {
    Message::text(what.to_string())
}

/// Gives a seat and says what to answer, or why not.
fn sit(
    all: &Shared,
    limits: &Limits,
    from: IpAddr,
    hello: &str,
    me: &Sender<Message>,
) -> Result<(Seat, Value), &'static str> {
    let hello: Value = serde_json::from_str(hello).map_err(|_| "hello")?;
    let mut all = all.lock().unwrap();
    all.wrong.retain(|_, w| {
        w.retain(|t| t.elapsed() < Duration::from_secs(60));
        !w.is_empty()
    });
    let back = hello["token"].as_str();
    // Each keeps its place for a while after everybody left.
    let crowded = all.rooms.len() >= limits.people;
    if hello["open"] == true && back.is_none() {
        if crowded {
            return Err("full");
        }
        let (code, token) = (all.new_code(), random(TOKEN));
        return Ok(all.open(code, token, me));
    }
    if all.wrong.get(&from).is_some_and(|w| w.len() >= limits.wrong_codes) {
        return Err("wait");
    }
    let wanted = hello[if back.is_some() { "code" } else { "join" }].as_str().ok_or("hello")?;
    let id = all.codes.get(wanted).copied();
    if let (None, Some(token)) = (id, back) {
        let fits = |s: &str, long| s.len() == long && s.bytes().all(|b| LETTERS.contains(&b));
        if fits(wanted, CODE) && fits(token, TOKEN) {
            if crowded {
                return Err("full");
            }
            // Else this would tell which codes are taken, as often as one likes.
            all.wrong.entry(from).or_default().push(Instant::now());
            return Ok(all.open(wanted.into(), token.into(), me));
        }
    }
    let Some(id) = id else {
        all.wrong.entry(from).or_default().push(Instant::now());
        return Err("code");
    };
    let room = all.rooms.get_mut(&id).ok_or("code")?;
    let number = room.last.checked_add(1).ok_or("full")?;
    if let Some(token) = back {
        if token != room.token {
            all.wrong.entry(from).or_default().push(Instant::now());
            return Err("taken");
        }
        room.last = number;
        // The old connection may not know yet that it is over; without a way in, it ends.
        room.host = (number, Some(me.clone()));
        room.friends.retain(|_, f| f.to.try_send(text(json!({ "new": true }))).is_ok());
        return Ok((Seat { room: id, number }, json!({ "code": room.code, "token": room.token, "here": room.here() })));
    }
    if room.friends.len() + 1 >= limits.in_room {
        return Err("full");
    }
    room.last = number;
    room.tell_host(json!({ "came": number }));
    room.friends.insert(number, Friend { to: me.clone(), takes_part: false });
    Ok((Seat { room: id, number }, json!({ "in": number })))
}

/// Does what somebody asks of the pipe itself. `false` when they are to go.
fn heed(all: &Shared, seat: &Seat, what: &str) -> bool {
    let Ok(what) = serde_json::from_str::<Value>(what) else { return true };
    let mut all = all.lock().unwrap();
    let fresh = all.new_code();
    let Some(room) = all.rooms.get_mut(&seat.room) else { return false };
    if room.host.0 != seat.number {
        if let Some(f) = room.friends.get_mut(&seat.number) {
            f.takes_part |= what["in"] == true;
        }
        return true;
    }
    if what["end"] == true {
        all.end(seat.room);
        return false;
    }
    if what["go"] == true {
        room.host.1 = None;
        if !all.hand_over(seat.room) {
            all.end(seat.room);
        }
        return false;
    }
    if let Some(n) = what["out"].as_u64().and_then(|n| u16::try_from(n).ok()) {
        let old = std::mem::replace(&mut room.code, fresh.clone());
        // Whoever heard it first may be gone already, and still knows the code.
        if room.friends.remove(&n).is_some() {
            room.tell_host(json!({ "left": n }));
        }
        room.tell_host(json!({ "code": fresh }));
        all.codes.remove(&old);
        all.codes.insert(fresh, seat.room);
    }
    true
}

/// Passes bytes on. Whoever does not take them in time is let go: `false` when that is the sender.
fn pass(all: &Shared, seat: &Seat, bytes: &[u8]) -> bool {
    let mut all = all.lock().unwrap();
    let Some(room) = all.rooms.get_mut(&seat.room) else { return false };
    if seat.number != room.host.0 {
        let marked = Message::binary([&seat.number.to_be_bytes(), bytes].concat());
        if let Some(h) = &room.host.1
            && h.try_send(marked).is_err()
        {
            (room.host.1, room.away) = (None, Instant::now());
        }
        // One that was put out is no longer among them.
        return room.friends.contains_key(&seat.number);
    }
    let Some((to, bytes)) = bytes.split_first_chunk::<2>() else { return true };
    let (to, message) = (u16::from_be_bytes(*to), Message::binary(bytes.to_vec()));
    room.friends.retain(|n, f| (to != 0 && to != *n) || f.to.try_send(message.clone()).is_ok());
    true
}

fn leave(all: &Shared, seat: &Seat) {
    let mut all = all.lock().unwrap();
    let Some(room) = all.rooms.get_mut(&seat.room) else { return };
    if room.host.0 == seat.number {
        (room.host.1, room.away) = (None, Instant::now());
    } else {
        // It may be gone already, for being too slow or put out.
        room.friends.remove(&seat.number);
        room.tell_host(json!({ "left": seat.number }));
    }
}

/// What a browser gets: the page of a room, or a way back to the app's own.
fn page(head: &str) -> String {
    let path = head.split(' ').nth(1).unwrap_or_default().trim_start_matches('/');
    let code: String = path.chars().filter(|c| *c != '-').take(CODE + 1).collect::<String>().to_ascii_uppercase();
    let known = code.len() == CODE && code.bytes().all(|b| LETTERS.contains(&b));
    let (status, body) = if known {
        let shown = format!("{}-{}", &code[..3], &code[3..]);
        ("200 OK", include_str!("page.html").replace("CODE", &shown).replace("PLAIN", &code))
    } else {
        ("404 Not Found", "There is no room here.".into())
    };
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'\r\n\r\n{body}",
        body.len()
    )
}

/// The head of a request that is not for a room's connection; it is taken off the stream only then.
async fn browser(stream: &TcpStream) -> Option<String> {
    let mut head = vec![0; 8 << 10];
    loop {
        let n = stream.peek(&mut head).await.ok().filter(|n| *n > 0)?;
        let so_far = String::from_utf8_lossy(&head[..n]);
        if so_far.contains("\r\n\r\n") || n == head.len() {
            let asks = so_far.to_ascii_lowercase().contains("upgrade: websocket");
            return (!asks).then(|| so_far.into_owned());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// nginx says whose connection it is; it is the only one that can reach this port.
fn real_address(request: &Request, socket: IpAddr) -> IpAddr {
    let told = request.headers().get("x-real-ip").and_then(|v| v.to_str().ok()?.parse().ok());
    match told.filter(|_| socket.is_loopback()).unwrap_or(socket) {
        // One home has as many of these as it likes, all with the same first half.
        IpAddr::V6(a) => IpAddr::V6((a.to_bits() >> 64 << 64).into()),
        v4 => v4,
    }
}

async fn talk(mut stream: TcpStream, from: SocketAddr, all: &Shared, limits: &Limits) -> Option<()> {
    let _ = stream.set_nodelay(true);
    if let Some(head) = timeout(limits.hello, browser(&stream)).await.ok()? {
        // What stays unread would break the connection off before the page has arrived.
        let _ = stream.try_read(&mut vec![0; 8 << 10]);
        let _ = timeout(limits.hello, stream.write_all(page(&head).as_bytes())).await;
        let _ = stream.shutdown().await;
        return None;
    }
    let config = WebSocketConfig::default()
        .read_buffer_size(4 << 10)
        .write_buffer_size(0)
        .max_message_size(Some(limits.message))
        .max_frame_size(Some(limits.message));
    let mut address = from.ip();
    #[allow(clippy::result_large_err)] // the library's own type
    let look = |request: &Request, response: Response| {
        address = real_address(request, address);
        // Only browsers say where a page is from, and no page has a reason to be here.
        if request.headers().contains_key("origin") {
            return Err(Response::builder().status(403).body(None).expect("nothing is missing"));
        }
        Ok(response)
    };
    let shaken = tokio_tungstenite::accept_hdr_async_with_config(stream, look, Some(config));
    let mut socket = timeout(limits.hello, shaken).await.ok()?.ok()?;
    let hello = timeout(limits.hello, socket.next()).await.ok()??.ok()?;
    let (me, mut inbox) = channel(32);
    let (seat, welcome) = match sit(all, limits, address, hello.to_text().ok()?, &me) {
        Ok(seat) => seat,
        Err(why) => {
            let _ = socket.send(text(json!({ "no": why }))).await;
            return None;
        }
    };
    // Only the room keeps a way in, so the inbox closes when the room lets go.
    drop(me);
    if socket.send(text(welcome)).await.is_ok() {
        converse(&mut socket, &mut inbox, &seat, all, limits).await;
    }
    leave(all, &seat);
    // "The room is over" may still wait there. And a connection that is dropped with something unread in it is cut,
    // with what was on its way.
    let bye = async {
        while let Ok(m) = inbox.try_recv() {
            socket.send(m).await?;
        }
        socket.close(None).await?;
        while let Some(Ok(_)) = socket.next().await {}
        Ok::<_, tokio_tungstenite::tungstenite::Error>(())
    };
    let _ = timeout(limits.hello.min(Duration::from_secs(2)), bye).await;
    None
}

async fn converse(
    socket: &mut tokio_tungstenite::WebSocketStream<TcpStream>,
    inbox: &mut Receiver<Message>,
    seat: &Seat,
    all: &Shared,
    limits: &Limits,
) {
    let mut ping = interval(limits.silent / 3);
    let mut last = Instant::now();
    let (rate, burst) = limits.pace;
    let (mut may, mut counted) = (burst, Instant::now());
    loop {
        tokio::select! {
            out = inbox.recv() => match out {
                Some(m) => match timeout(limits.hello, socket.send(m)).await {
                    Ok(Ok(())) => {}
                    _ => return,
                },
                None => return,
            },
            _ = ping.tick() => {
                if last.elapsed() > limits.silent || socket.send(Message::Ping(Default::default())).await.is_err() {
                    return;
                }
            }
            got = socket.next() => {
                let Some(Ok(m)) = got else { return };
                last = Instant::now();
                // A host speaks to each friend.
                let each = match all.lock().unwrap().rooms.get(&seat.room) {
                    Some(r) if r.host.0 == seat.number => r.friends.len().max(1) as f64,
                    _ => 1.0,
                };
                let to_all = matches!(&m, Message::Binary(b) if b.starts_with(&[0, 0]));
                let cost = cost(m.len()) * if to_all { each } else { 1.0 };
                may = (may + counted.elapsed().as_secs_f64() * rate * each).min(burst * each) - cost;
                counted = Instant::now();
                if may < 0.0 {
                    return;
                }
                match m {
                    Message::Binary(b) if !pass(all, seat, &b) => return,
                    Message::Text(t) if !heed(all, seat, &t) => return,
                    Message::Close(_) => return,
                    _ => {}
                }
            }
        }
    }
}

async fn serve(listener: TcpListener, all: Shared, limits: Limits) {
    let rooms = all.clone();
    tokio::spawn(async move {
        let mut again = interval((limits.host_away / 10).max(Duration::from_millis(10)));
        loop {
            again.tick().await;
            rooms.lock().unwrap().tidy(&limits);
        }
    });
    loop {
        let Ok((stream, from)) = listener.accept().await else {
            // Out of file handles, most likely; they come back.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let all = all.clone();
        tokio::spawn(async move {
            let room_for_one = {
                let mut a = all.lock().unwrap();
                a.people += 1;
                a.people <= limits.people
            };
            if room_for_one {
                talk(stream, from, &all, &limits).await;
            }
            all.lock().unwrap().people -= 1;
        });
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let address = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:8770".into());
    match TcpListener::bind(&address).await {
        Ok(listener) => {
            println!("listening on {}", listener.local_addr().map_or(address, |a| a.to_string()));
            serve(listener, Shared::default(), LIMITS).await;
        }
        Err(e) => {
            eprintln!("cannot listen on {address}: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

    type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

    async fn pipe(limits: Limits) -> (String, Shared) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (url, all) = (format!("ws://{}", l.local_addr().unwrap()), Shared::default());
        tokio::spawn(serve(l, all.clone(), limits));
        (url, all)
    }
    async fn say(url: &str, hello: Value) -> (Socket, Value) {
        let (mut s, _) = connect_async(url).await.unwrap();
        s.send(Message::text(hello.to_string())).await.unwrap();
        let v = word(&mut s).await;
        (s, v)
    }
    async fn next(s: &mut Socket) -> Option<Message> {
        loop {
            match timeout(Duration::from_secs(5), s.next()).await.expect("an answer in time") {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
                Some(Ok(m)) => return Some(m),
            }
        }
    }
    async fn word(s: &mut Socket) -> Value {
        serde_json::from_str(next(s).await.unwrap().to_text().unwrap()).unwrap()
    }
    async fn bytes(s: &mut Socket) -> Vec<u8> {
        next(s).await.unwrap().into_data().to_vec()
    }
    async fn open(url: &str) -> (Socket, String) {
        let (s, v) = say(url, json!({ "open": true })).await;
        (s, v["code"].as_str().unwrap().into())
    }

    #[tokio::test]
    async fn bytes_go_between_the_host_and_each_friend_only() {
        let (url, _) = pipe(LIMITS).await;
        let (mut host, code) = open(&url).await;
        assert!(code.len() == CODE && code.bytes().all(|b| LETTERS.contains(&b)));
        let (mut a, v) = say(&url, json!({ "join": code })).await;
        assert_eq!(v, json!({ "in": 1 }));
        assert_eq!(word(&mut host).await, json!({ "came": 1 }));
        let (mut b, _) = say(&url, json!({ "join": code })).await;
        assert_eq!(word(&mut host).await, json!({ "came": 2 }));

        a.send(Message::binary(b"hi".to_vec())).await.unwrap();
        assert_eq!(bytes(&mut host).await, b"\0\x01hi");
        host.send(Message::binary(b"\0\x02to b".to_vec())).await.unwrap();
        host.send(Message::binary(b"\0\0to all".to_vec())).await.unwrap();
        assert_eq!(bytes(&mut b).await, b"to b");
        assert_eq!(bytes(&mut b).await, b"to all");
        assert_eq!(bytes(&mut a).await, b"to all");

        drop(a);
        assert_eq!(word(&mut host).await, json!({ "left": 1 }));
        host.send(Message::text(json!({ "end": true }).to_string())).await.unwrap();
        assert!(next(&mut b).await.is_none());
        assert_eq!(say(&url, json!({ "join": code })).await.1, json!({ "no": "code" }));
    }

    #[tokio::test]
    async fn the_last_words_arrive_also_when_a_friend_is_speaking() {
        let (url, _) = pipe(LIMITS).await;
        for round in 0..60 {
            let (mut host, code) = open(&url).await;
            let (mut a, _) = say(&url, json!({ "join": code })).await;
            assert_eq!(word(&mut host).await, json!({ "came": 1 }));
            let last = if round % 2 == 0 { json!({ "end": true }) } else { json!({ "out": 1 }) };
            host.send(Message::binary(b"\0\0over".to_vec())).await.unwrap();
            host.send(Message::text(last.to_string())).await.unwrap();
            for _ in 0..5 {
                let _ = a.send(Message::binary(b"what time is it?".to_vec())).await;
            }
            assert_eq!(bytes(&mut a).await, b"over", "round {round}");
        }
    }

    #[tokio::test]
    async fn who_is_put_out_and_was_quicker_to_go_does_not_know_the_code_either() {
        let (url, _) = pipe(LIMITS).await;
        let (mut host, code) = open(&url).await;
        let (a, _) = say(&url, json!({ "join": code })).await;
        assert_eq!(word(&mut host).await, json!({ "came": 1 }));
        drop(a);
        assert_eq!(word(&mut host).await, json!({ "left": 1 }));
        host.send(Message::text(json!({ "out": 1 }).to_string())).await.unwrap();
        let other = word(&mut host).await["code"].as_str().unwrap().to_string();
        assert_ne!(other, code);
        assert_eq!(say(&url, json!({ "join": code })).await.1, json!({ "no": "code" }));
        assert_eq!(say(&url, json!({ "join": other })).await.1, json!({ "in": 2 }));
    }

    #[tokio::test]
    async fn guessing_codes_ends_after_some() {
        let (url, _) = pipe(LIMITS).await;
        let (_host, code) = open(&url).await;
        for _ in 0..LIMITS.wrong_codes {
            assert_eq!(say(&url, json!({ "join": "000000" })).await.1, json!({ "no": "code" }));
        }
        assert_eq!(say(&url, json!({ "join": code })).await.1, json!({ "no": "wait" }));
    }

    #[tokio::test]
    async fn codes_are_not_found_by_opening_them_again_either() {
        let (url, _) = pipe(LIMITS).await;
        let (_host, code) = open(&url).await;
        let token = "0".repeat(TOKEN);
        for n in 0..LIMITS.wrong_codes {
            let free = format!("AAAA{n:02}");
            assert_eq!(say(&url, json!({ "open": true, "code": free, "token": token })).await.1["code"], json!(free));
        }
        let taken = json!({ "open": true, "code": code, "token": token });
        assert_eq!(say(&url, taken).await.1, json!({ "no": "wait" }));
    }

    #[tokio::test]
    async fn rooms_that_are_left_empty_do_not_pile_up() {
        let (url, all) = pipe(Limits { people: 3, ..LIMITS }).await;
        for _ in 0..3 {
            drop(open(&url).await);
            while all.lock().unwrap().people > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        assert_eq!(say(&url, json!({ "open": true })).await.1, json!({ "no": "full" }));
    }

    #[tokio::test]
    async fn a_web_page_cannot_use_its_visitors() {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let (url, _) = pipe(LIMITS).await;
        let mut request = url.into_client_request().unwrap();
        request.headers_mut().insert("origin", "https://evil.example".parse().unwrap());
        assert!(connect_async(request).await.is_err());
    }

    #[tokio::test]
    async fn one_message_to_all_counts_for_each() {
        let (url, _) = pipe(LIMITS).await;
        let (mut host, code) = open(&url).await;
        let (mut a, _) = say(&url, json!({ "join": code })).await;
        let (_b, _) = say(&url, json!({ "join": code })).await;
        // 20 at once, so 10 to both.
        for _ in 0..30 {
            let _ = host.send(Message::binary(b"\0\0x".to_vec())).await;
        }
        let mut heard = 0;
        while let Ok(Some(Ok(m))) = timeout(Duration::from_millis(500), a.next()).await {
            heard += usize::from(m.is_binary());
        }
        assert!((8..13).contains(&heard), "{heard}");
    }

    #[test]
    fn long_messages_cost_more() {
        assert_eq!([0, 100, 16 << 10, 64 << 10].map(cost), [1.0, 1.0, 1.0, 4.0]);
    }

    #[test]
    fn a_whole_home_network_is_one_address() {
        let of = |told: &str| {
            let request = Request::builder().header("x-real-ip", told).body(()).unwrap();
            real_address(&request, "127.0.0.1".parse().unwrap()).to_string()
        };
        assert_eq!(of("203.0.113.9"), "203.0.113.9");
        assert_eq!(of("2001:db8:1:2:aaaa::1"), of("2001:db8:1:2:bbbb:1:2:3"));
        assert_ne!(of("2001:db8:1:2::1"), of("2001:db8:1:3::1"));
    }

    #[tokio::test]
    async fn a_full_room_and_a_full_pipe_refuse() {
        let (url, all) = pipe(Limits { in_room: 2, people: 3, ..LIMITS }).await;
        let (_host, code) = open(&url).await;
        let (_a, v) = say(&url, json!({ "join": code })).await;
        assert_eq!(v, json!({ "in": 1 }));
        let (b, v) = say(&url, json!({ "join": code })).await;
        assert_eq!(v, json!({ "no": "full" }));
        drop(b);
        while all.lock().unwrap().people > 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (_host2, _) = open(&url).await;
        assert!(connect_async(&url).await.is_err());
    }

    #[tokio::test]
    async fn too_much_and_too_fast_are_let_go() {
        let (url, _) = pipe(LIMITS).await;
        let (mut host, code) = open(&url).await;
        let (mut big, _) = say(&url, json!({ "join": code })).await;
        let _ = big.send(Message::binary(vec![0; LIMITS.message + 1])).await;
        assert!(next(&mut big).await.is_none());
        let (mut fast, _) = say(&url, json!({ "join": code })).await;
        for _ in 0..40 {
            let _ = fast.send(Message::binary(vec![1])).await;
        }
        assert!(next(&mut fast).await.is_none());
        // The room goes on.
        let (mut ok, _) = say(&url, json!({ "join": code })).await;
        host.send(Message::binary(b"\0\0on".to_vec())).await.unwrap();
        assert_eq!(bytes(&mut ok).await, b"on");
    }

    #[tokio::test]
    async fn who_says_nothing_is_let_go() {
        let quick = Limits {
            hello: Duration::from_millis(100),
            silent: Duration::from_millis(150),
            host_away: Duration::from_millis(20),
            empty: Duration::from_millis(50),
            ..LIMITS
        };
        let (url, all) = pipe(quick).await;
        let (_mute, _) = connect_async(&url).await.unwrap();
        // It does not read, so it does not answer pings.
        let (_gone, _) = open(&url).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let all = all.lock().unwrap();
        assert_eq!((all.people, all.rooms.len(), all.codes.len()), (0, 0, 0));
    }

    async fn ask(s: &mut Socket, what: Value) {
        s.send(Message::text(what.to_string())).await.unwrap();
    }

    #[tokio::test]
    async fn a_host_that_comes_back_in_time_has_its_room_again() {
        let (url, _) = pipe(LIMITS).await;
        let (host, v) = say(&url, json!({ "open": true })).await;
        let (code, token) = (v["code"].clone(), v["token"].clone());
        let (mut a, _) = say(&url, json!({ "join": code })).await;
        drop(host);
        let wrong = say(&url, json!({ "open": true, "code": code, "token": "x" })).await.1;
        assert_eq!(wrong, json!({ "no": "taken" }));
        let (mut host, v) = say(&url, json!({ "open": true, "code": code, "token": token })).await;
        assert_eq!(v, json!({ "code": code, "token": token, "here": [1] }));
        assert_eq!(word(&mut a).await, json!({ "new": true }));
        host.send(Message::binary(b"\0\0again".to_vec())).await.unwrap();
        assert_eq!(bytes(&mut a).await, b"again");
        a.send(Message::binary(b"hi".to_vec())).await.unwrap();
        assert_eq!(bytes(&mut host).await, b"\0\x01hi");
    }

    #[tokio::test]
    async fn after_a_restart_the_host_opens_the_same_room() {
        let (first, _) = pipe(LIMITS).await;
        let key = say(&first, json!({ "open": true })).await.1;
        let (url, _) = pipe(LIMITS).await;
        let again = json!({ "open": true, "code": key["code"], "token": key["token"] });
        let (_host, v) = say(&url, again).await;
        assert_eq!(v, key);
        assert_eq!(say(&url, json!({ "join": key["code"] })).await.1, json!({ "in": 1 }));
        for (code, token) in [("K7P2MX", "x"), ("<b>", key["token"].as_str().unwrap())] {
            let odd = json!({ "open": true, "code": code, "token": token });
            assert_eq!(say(&url, odd).await.1, json!({ "no": "code" }));
        }
    }

    #[tokio::test]
    async fn the_friend_who_is_there_longest_and_takes_part_becomes_the_host() {
        let (url, _) = pipe(Limits { host_away: Duration::from_millis(80), ..LIMITS }).await;
        let (host, v) = say(&url, json!({ "open": true })).await;
        let code = v["code"].clone();
        // The first only looks.
        let (mut looks, _) = say(&url, json!({ "join": code })).await;
        let (mut b, _) = say(&url, json!({ "join": code })).await;
        let (mut c, _) = say(&url, json!({ "join": code })).await;
        ask(&mut b, json!({ "in": true })).await;
        ask(&mut c, json!({ "in": true })).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        drop(host);
        let word_b = word(&mut b).await;
        assert_eq!((&word_b["host"], &word_b["code"], &word_b["here"]), (&json!(true), &code, &json!([1, 3])));
        assert_ne!(word_b["token"], v["token"]);
        assert_eq!(word(&mut c).await, json!({ "new": true }));
        assert_eq!(word(&mut looks).await, json!({ "new": true }));
        c.send(Message::binary(b"hi".to_vec())).await.unwrap();
        assert_eq!(bytes(&mut b).await, b"\0\x03hi");
        // The old host is a friend like any other now.
        let old = say(&url, json!({ "open": true, "code": code, "token": v["token"] })).await.1;
        assert_eq!(old, json!({ "no": "taken" }));
        assert_eq!(say(&url, json!({ "join": code })).await.1, json!({ "in": 4 }));
        assert_eq!(word(&mut b).await, json!({ "came": 4 }));
        // One that goes on purpose does not keep them waiting.
        ask(&mut b, json!({ "go": true })).await;
        assert_eq!(word(&mut c).await["host"], json!(true));
    }

    #[tokio::test]
    async fn who_is_put_out_cannot_come_back() {
        let (url, _) = pipe(LIMITS).await;
        let (mut host, code) = open(&url).await;
        let (mut a, _) = say(&url, json!({ "join": code })).await;
        let (mut b, _) = say(&url, json!({ "join": code })).await;
        assert_eq!((word(&mut host).await, word(&mut host).await), (json!({ "came": 1 }), json!({ "came": 2 })));
        // Only the host can.
        ask(&mut b, json!({ "out": 1 })).await;
        ask(&mut host, json!({ "out": 1 })).await;
        assert!(next(&mut a).await.is_none());
        assert_eq!(word(&mut host).await, json!({ "left": 1 }));
        let new = word(&mut host).await["code"].clone();
        assert_eq!(say(&url, json!({ "join": code })).await.1, json!({ "no": "code" }));
        assert_eq!(say(&url, json!({ "join": new })).await.1, json!({ "in": 3 }));
        host.send(Message::binary(b"\0\0on".to_vec())).await.unwrap();
        assert_eq!(bytes(&mut b).await, b"on");
    }

    #[tokio::test]
    async fn a_browser_gets_a_page_with_the_code() {
        use tokio::io::AsyncReadExt;
        let (url, _) = pipe(LIMITS).await;
        let get = async |path: &str| {
            let mut s = TcpStream::connect(url.trim_start_matches("ws://")).await.unwrap();
            s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).await.unwrap();
            let mut got = String::new();
            s.read_to_string(&mut got).await.unwrap();
            got
        };
        let page = get("/k7p-2mx").await;
        assert!(page.starts_with("HTTP/1.1 200") && page.contains("K7P-2MX"), "{page}");
        assert!(page.contains("nadavoria://join/K7P2MX"));
        for path in ["/", "/<script>", "/K7P2MXX", "/é7P2MX"] {
            assert!(get(path).await.starts_with("HTTP/1.1 404"), "{path}");
        }
    }
}
