use super::*;
use async_tungstenite::{
    WebSocketStream,
    tokio::{ConnectStream, connect_async_with_config},
    tungstenite::{
        self, Bytes, Message, client::IntoClientRequest, http::HeaderValue,
        protocol::WebSocketConfig,
    },
};
use futures_util::StreamExt;
use url::Url;

const NOISE_PROTOCOL: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const NOISE_MESSAGE_LIMIT: usize = 65_535;
const TAG_SIZE: usize = 16;
const FRAGMENT_SIZE: usize = 60_000;
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(70);
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) type Socket = WebSocketStream<ConnectStream>;

pub(super) async fn connect(
    url: &str,
    role: &str,
    id: &str,
    token: Option<&str>,
) -> Result<Socket> {
    let invalid_origin = t("Expected an HTTPS origin", "中继地址须为 HTTPS 源地址");
    let mut origin = Url::parse(url).map_err(|_| anyhow::anyhow!(invalid_origin))?;
    ensure!(
        origin.scheme() == "https"
            && origin.host_str().is_some()
            && origin.port() != Some(0)
            && origin.origin().ascii_serialization() == url,
        invalid_origin
    );
    match role {
        "host" | "client" => {
            decode_key(id).context(t("Invalid host ID", "主机 ID 无效"))?;
        }
        "channel" => {
            let channel = Uuid::parse_str(id).context(t("Invalid channel ID", "通道 ID 无效"))?;
            ensure!(
                channel.get_version() == Some(uuid::Version::Random)
                    && channel.get_variant() == uuid::Variant::RFC4122
                    && channel.to_string() == id,
                t("Invalid channel ID", "通道 ID 无效")
            );
        }
        _ => bail!(t("Invalid relay route", "中继路由无效")),
    }

    origin
        .set_scheme("wss")
        .map_err(|_| anyhow::anyhow!(invalid_origin))?;
    origin.set_path(&format!("/v2/{role}/{id}"));
    let mut request = origin.as_str().into_client_request()?;
    if role == "client" {
        ensure!(
            token.is_none(),
            t(
                "Client connections forbid a relay token",
                "客户端连接不得携带中继令牌"
            )
        );
    } else {
        let token = token
            .filter(|token| {
                token.len() == 43
                    && token
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            })
            .context(t("Invalid relay token", "中继令牌无效"))?;
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))?;
        authorization.set_sensitive(true);
        request.headers_mut().insert("Authorization", authorization);
    }

    let config = WebSocketConfig::default()
        .max_message_size(Some(NOISE_MESSAGE_LIMIT))
        .max_frame_size(Some(NOISE_MESSAGE_LIMIT));
    let handshake = connect_async_with_config(request, Some(config));
    match timeout(Duration::from_secs(30), handshake)
        .await
        .context(ErrorCode::Timeout.message(t("Cloud connection timed out", "连接云端超时")))?
    {
        Ok((socket, _)) => Ok(socket),
        Err(tungstenite::Error::Http(response)) => {
            let status = response.status().as_u16();
            let error =
                match status {
                    401 | 403 => ErrorCode::Forbidden.message(t(
                        "Access denied. Check the relay URL and token.",
                        "中继拒绝访问，请检查中继地址和令牌",
                    )),
                    409 => ErrorCode::Conflict
                        .message(t("Host is already registered", "主机已在中继注册")),
                    503 => ErrorCode::Disconnected
                        .message(t("Host is offline or busy", "主机离线或繁忙")),
                    504 => ErrorCode::Timeout.message(t(
                        "Host did not open the channel in time",
                        "主机未及时打开通道",
                    )),
                    _ => ErrorCode::Disconnected.message(crate::tf!(
                        "Cloud relay returned HTTP {status}",
                        "云中继返回 HTTP {status}"
                    )),
                };
            Err(error.into())
        }
        Err(error) => Err(error).context(
            ErrorCode::Disconnected
                .message(t("Failed to connect to the cloud relay", "无法连接云中继")),
        ),
    }
}

fn noise_builder<'a>() -> Result<snow::Builder<'a>> {
    Ok(snow::Builder::new(NOISE_PROTOCOL.parse()?))
}

fn decode_key(value: &str) -> Result<[u8; 32]> {
    let invalid = t("Invalid Base64URL key", "Base64URL 密钥无效");
    ensure!(value.len() == 43, invalid);
    let mut key = [0; 32];
    let size = URL_SAFE_NO_PAD
        .decode_slice(value, &mut key)
        .context(invalid)?;
    ensure!(size == key.len(), invalid);
    Ok(key)
}

pub(super) fn keypair() -> Result<(String, String)> {
    let keys = noise_builder()?.generate_keypair()?;
    Ok((
        URL_SAFE_NO_PAD.encode(keys.private),
        URL_SAFE_NO_PAD.encode(keys.public),
    ))
}

fn binary_message(frame: Option<tungstenite::Result<Message>>) -> Result<Option<Bytes>> {
    match frame.transpose()? {
        Some(Message::Binary(bytes)) => Ok(Some(bytes)),
        Some(Message::Ping(_) | Message::Pong(_)) => Ok(None),
        Some(Message::Close(_)) | None => Err(disconnected().into()),
        Some(_) => bail!(t(
            "Expected a binary WebSocket message",
            "需要 WebSocket 二进制消息"
        )),
    }
}

fn disconnected() -> CommandError {
    ErrorCode::Disconnected.message(t("Cloud channel closed", "云端通道已关闭"))
}

async fn read_handshake(socket: &mut Socket, state: &mut snow::HandshakeState) -> Result<()> {
    loop {
        if let Some(bytes) = binary_message(socket.next().await)? {
            ensure!(
                state.read_message(&bytes, &mut [])? == 0,
                t(
                    "Expected an empty Noise handshake payload",
                    "Noise 握手负载须为空"
                )
            );
            return Ok(());
        }
    }
}

async fn write_handshake(socket: &mut Socket, state: &mut snow::HandshakeState) -> Result<()> {
    // The empty IK initiator message is 96 bytes and the reply is 48 bytes.
    let mut bytes = vec![0; 96];
    let size = state.write_message(&[], &mut bytes)?;
    bytes.truncate(size);
    socket.send(Message::Binary(bytes.into())).await?;
    Ok(())
}

pub(super) struct Channel {
    socket: Option<Socket>,
    noise: snow::TransportState,
    fragment: Vec<u8>,
    received: Vec<u8>,
    heartbeat_deadline: Instant,
}

impl Channel {
    pub(super) async fn initiate(mut socket: Socket, secret: &str, host: &str) -> Result<Self> {
        let secret = decode_key(secret)?;
        let host = decode_key(host)?;
        let mut state = noise_builder()?
            .local_private_key(&secret)?
            .remote_public_key(&host)?
            .build_initiator()?;
        write_handshake(&mut socket, &mut state).await?;
        read_handshake(&mut socket, &mut state).await?;
        Self::new(socket, state)
    }

    pub(super) async fn accept(mut socket: Socket, secret: &str) -> Result<(Self, String)> {
        let secret = decode_key(secret)?;
        let mut state = noise_builder()?
            .local_private_key(&secret)?
            .build_responder()?;
        read_handshake(&mut socket, &mut state).await?;
        let client = state.get_remote_static().context(t(
            "Missing Noise client public key",
            "Noise 握手缺少客户端公钥",
        ))?;
        let client = URL_SAFE_NO_PAD.encode(client);
        write_handshake(&mut socket, &mut state).await?;
        Ok((Self::new(socket, state)?, client))
    }

    fn new(socket: Socket, state: snow::HandshakeState) -> Result<Self> {
        Ok(Self {
            socket: Some(socket),
            noise: state.into_transport_mode()?,
            fragment: vec![0; FRAGMENT_SIZE + 1],
            received: Vec::new(),
            heartbeat_deadline: Instant::now() + HEARTBEAT_TIMEOUT,
        })
    }

    pub(super) async fn send(&mut self, packet: &Value) -> Result<()> {
        let bytes = serde_json::to_vec(packet)?;
        ensure!(
            bytes.len() <= MAX_PACKET,
            t("Cloud packet is too large", "云端数据包过大")
        );
        // After an interrupted write the peer may have received only part of the packet.
        let mut socket = self.socket.take().context(disconnected())?;
        timeout(SEND_TIMEOUT, async {
            let mut chunks = bytes.chunks(FRAGMENT_SIZE).peekable();
            while let Some(chunk) = chunks.next() {
                let fragment = &mut self.fragment[..chunk.len() + 1];
                fragment[0] = u8::from(chunks.peek().is_some());
                fragment[1..].copy_from_slice(chunk);
                let mut encrypted = vec![0; fragment.len() + TAG_SIZE];
                let size = self.noise.write_message(fragment, &mut encrypted)?;
                encrypted.truncate(size);
                socket.send(Message::Binary(encrypted.into())).await?;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context(ErrorCode::Timeout.message(t("Cloud send timed out", "发送云端数据超时")))??;
        self.socket = Some(socket);
        Ok(())
    }

    pub(super) async fn recv(&mut self) -> Result<Value> {
        let socket = self.socket.as_mut().context(disconnected())?;
        let heartbeat_error =
            || ErrorCode::Timeout.message(t("Cloud heartbeat timed out", "云端通道心跳超时"));
        loop {
            // The deadline and partial packet survive cancellation at socket.next().
            ensure!(Instant::now() < self.heartbeat_deadline, heartbeat_error());
            let frame = timeout_at(self.heartbeat_deadline, socket.next())
                .await
                .with_context(heartbeat_error)?;
            let bytes = binary_message(frame)?;
            self.heartbeat_deadline = Instant::now() + HEARTBEAT_TIMEOUT;
            let Some(bytes) = bytes else { continue };
            let size = self.noise.read_message(&bytes, &mut self.fragment)?;
            ensure!(
                size >= 2 && self.fragment[0] <= 1 && self.received.len() + size - 1 <= MAX_PACKET,
                t("Invalid cloud packet fragment", "云端数据包分片无效")
            );
            self.received.extend_from_slice(&self.fragment[1..size]);
            if self.fragment[0] == 0 {
                let packet = serde_json::from_slice(&self.received);
                self.received.clear();
                return packet.context(t("Invalid cloud packet JSON", "云端数据包 JSON 无效"));
            }
        }
    }

    pub(super) async fn close(&mut self) {
        if let Some(mut socket) = self.socket.take() {
            let _ = timeout(CLOSE_TIMEOUT, async {
                let _ = socket.close(None).await;
                while let Some(Ok(_)) = socket.next().await {}
            })
            .await;
        }
    }
}
