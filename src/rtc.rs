//! One WebRTC viewer: H.264 track out, input data channel in.

use std::{
    error::Error,
    net::IpAddr,
    sync::{atomic::Ordering, Arc},
};

use serde_json::json;
use tokio::sync::{broadcast::error::RecvError, mpsc, watch};
use webrtc::{
    api::{
        interceptor_registry::register_default_interceptors,
        media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS},
        setting_engine::SettingEngine,
        APIBuilder,
    },
    ice::{mdns::MulticastDnsMode, network_type::NetworkType},
    interceptor::registry::Registry,
    media::Sample,
    peer_connection::{
        configuration::RTCConfiguration, peer_connection_state::RTCPeerConnectionState,
        sdp::session_description::RTCSessionDescription, RTCPeerConnection,
    },
    rtcp::payload_feedbacks::{
        full_intra_request::FullIntraRequest, picture_loss_indication::PictureLossIndication,
    },
    rtp_transceiver::rtp_codec::RTCRtpCodecCapability,
    track::track_local::{track_local_static_sample::TrackLocalStaticSample, TrackLocal},
};

use crate::{audio, clipboard, display, files, input, server::App, video::Hub};

/// Keeps the viewer count correct however the streaming task ends.
struct Viewer(Arc<Hub>);

impl Drop for Viewer {
    fn drop(&mut self) {
        self.0.viewers.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Keeps the listener count correct however the sound task ends.
struct Listener(Arc<audio::Sound>);

impl Drop for Listener {
    fn drop(&mut self) {
        self.0.listeners.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Text from the PC's clipboard, in pieces that fit a data channel message.
fn pieces(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let total = chars.len().div_ceil(8000).max(1);
    chars
        .chunks(8000)
        .enumerate()
        .map(|(i, part)| {
            let part: String = part.iter().collect();
            json!({"t": "clip", "i": i, "n": total, "text": part}).to_string()
        })
        .collect()
}

pub async fn answer(
    app: Arc<App>,
    offer: String,
    mut stop: watch::Receiver<u64>,
) -> Result<(Arc<RTCPeerConnection>, String), Box<dyn Error + Send + Sync>> {
    let hub = app.hub.clone();
    let lan_ip = app.ip;
    // Older pages ask for the picture only.
    let wants_sound = offer.contains("m=audio");
    // The generation this viewer was admitted with identifies its session.
    let session = *stop.borrow();
    display::session_started();
    let mut media = MediaEngine::default();
    media.register_default_codecs()?;
    let registry = register_default_interceptors(Registry::new(), &mut media)?;
    let mut settings = SettingEngine::default();
    settings.set_network_types(vec![NetworkType::Udp4]);
    // Safari and Chrome hide their address behind a .local name, which this
    // library resolves into a pair that never matches. Ignore those names; the
    // phone's own connectivity checks reveal its real address.
    settings.set_ice_multicast_dns_mode(MulticastDnsMode::Disabled);
    // Offer only the LAN address, not VM or VPN adapters.
    settings.set_ip_filter(Box::new(move |ip| ip == IpAddr::V4(lan_ip)));
    let api = APIBuilder::new()
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .with_setting_engine(settings)
        .build();
    let pc = Arc::new(api.new_peer_connection(RTCConfiguration::default()).await?);

    let track = Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_H264.to_owned(),
            clock_rate: 90000,
            sdp_fmtp_line:
                "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
                    .to_owned(),
            ..Default::default()
        },
        "screen".to_owned(),
        "t2remote".to_owned(),
    ));

    let data_app = app.clone();
    let clip_stop = stop.clone();
    pc.on_data_channel(Box::new(move |channel| {
        let (reply, mut replies) = mpsc::unbounded_channel::<String>();
        // Weak: the channel owns the handler that owns `reply`.
        let weak = Arc::downgrade(&channel);
        let mut copied = clipboard::subscribe();
        let clip_reply = reply.clone();
        let mut ended = clip_stop.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    text = copied.recv() => match text {
                        Ok(text) => {
                            if pieces(&text).into_iter().any(|p| clip_reply.send(p).is_err()) {
                                break;
                            }
                        }
                        Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => break,
                    },
                    // Replaced or disconnected: no more clipboard for this viewer.
                    _ = ended.changed() => break,
                    () = clip_reply.closed() => break,
                }
            }
        });
        let app = data_app.clone();
        tokio::spawn(async move {
            while let Some(text) = replies.recv().await {
                let Some(channel) = weak.upgrade() else { break };
                if channel.send_text(text).await.is_err() {
                    break;
                }
            }
        });
        channel.on_message(Box::new(move |message| {
            let asks_for_files = serde_json::from_slice::<serde_json::Value>(&message.data)
                .is_ok_and(|m| m["t"] == "files");
            // Messages still arriving after a disconnect must get nothing.
            if asks_for_files && *app.generation.borrow() == session {
                let answer = json!({
                    "t": "files",
                    "token": app.files.issue(),
                    "now": files::unix_now(),
                    "roots": app.files.root_names(),
                });
                let _ = reply.send(answer.to_string());
            } else if !asks_for_files {
                input::handle(&message.data, &reply, session);
            }
            Box::pin(async {})
        }));
        channel.on_close(Box::new(|| {
            input::release();
            Box::pin(async {})
        }));
        Box::pin(async {})
    }));
    let (state_tx, mut state_rx) = watch::channel(RTCPeerConnectionState::New);
    pc.on_peer_connection_state_change(Box::new(move |state| {
        crate::logfile::line(&format!("webrtc: {state}"));
        let _ = state_tx.send(state);
        Box::pin(async {})
    }));

    // The track must exist before the offer is applied so it takes the offered
    // video line; added afterwards it is never started.
    let sender = pc
        .add_track(track.clone() as Arc<dyn TrackLocal + Send + Sync>)
        .await?;
    let sound_track = Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_OPUS.to_owned(),
            clock_rate: 48000,
            channels: 2,
            sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
            ..Default::default()
        },
        "sound".to_owned(),
        // The same stream as the picture, so the browser keeps them in sync.
        "t2remote".to_owned(),
    ));
    if wants_sound {
        let sound_sender = pc
            .add_track(sound_track.clone() as Arc<dyn TrackLocal + Send + Sync>)
            .await?;
        // Feedback has to be read for the sender to keep working.
        tokio::spawn(async move { while sound_sender.read_rtcp().await.is_ok() {} });
    }
    pc.set_remote_description(RTCSessionDescription::offer(offer)?)
        .await?;
    let answer = pc.create_answer(None).await?;
    let mut gathered = pc.gathering_complete_promise().await;
    pc.set_local_description(answer).await?;
    let _ = gathered.recv().await;
    let sdp = pc
        .local_description()
        .await
        .ok_or("no local description")?
        .sdp;

    // The browser asks for a key frame after packet loss.
    let rtcp_hub = hub.clone();
    tokio::spawn(async move {
        while let Ok((packets, _)) = sender.read_rtcp().await {
            let wants_key = packets.iter().any(|p| {
                p.as_any().is::<PictureLossIndication>() || p.as_any().is::<FullIntraRequest>()
            });
            if wants_key {
                rtcp_hub.need_key.store(true, Ordering::SeqCst);
            }
        }
    });

    if wants_sound {
        let sound = app.sound.clone();
        let mut state = state_rx.clone();
        let mut ended = stop.clone();
        tokio::spawn(async move {
            let connected = state
                .wait_for(|s| *s != RTCPeerConnectionState::New && *s != RTCPeerConnectionState::Connecting)
                .await
                .is_ok_and(|s| *s == RTCPeerConnectionState::Connected);
            if !connected {
                return;
            }
            let mut packets = sound.packets.subscribe();
            sound.listeners.fetch_add(1, Ordering::SeqCst);
            let _listener = Listener(sound.clone());
            loop {
                tokio::select! {
                    packet = packets.recv() => match packet {
                        Ok(data) => {
                            let sample = Sample { data, duration: audio::PACKET, ..Default::default() };
                            if sound_track.write_sample(&sample).await.is_err() { break; }
                        }
                        Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => break,
                    },
                    changed = state.changed() => {
                        if changed.is_err() || matches!(
                            *state.borrow(),
                            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
                        ) {
                            break;
                        }
                    }
                    _ = ended.changed() => break,
                }
            }
        });
    }

    let stream_pc = pc.clone();
    tokio::spawn(async move {
        let connected = state_rx
            .wait_for(|s| {
                matches!(
                    s,
                    RTCPeerConnectionState::Connected
                        | RTCPeerConnectionState::Failed
                        | RTCPeerConnectionState::Closed
                )
            })
            .await
            .map(|s| *s == RTCPeerConnectionState::Connected)
            .unwrap_or(false);
        if connected {
            let mut frames = hub.frames.subscribe();
            hub.viewers.fetch_add(1, Ordering::SeqCst);
            let _viewer = Viewer(hub.clone());
            hub.need_key.store(true, Ordering::SeqCst);
            // Deltas are useless until a key frame has been sent.
            let mut synced = false;
            loop {
                tokio::select! {
                    frame = frames.recv() => match frame {
                        Ok(frame) => {
                            synced |= frame.key;
                            if !synced { continue; }
                            let sample = Sample {
                                data: frame.data,
                                duration: frame.duration,
                                ..Default::default()
                            };
                            if track.write_sample(&sample).await.is_err() { break; }
                        }
                        Err(RecvError::Lagged(_)) => {
                            synced = false;
                            hub.need_key.store(true, Ordering::SeqCst);
                        }
                        Err(RecvError::Closed) => break,
                    },
                    changed = state_rx.changed() => {
                        if changed.is_err() || matches!(
                            *state_rx.borrow(),
                            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
                        ) {
                            break;
                        }
                    }
                    // A newer viewer replaces this one.
                    _ = stop.changed() => break,
                }
            }
        }
        input::release();
        display::session_ended(session);
        let _ = stream_pc.close().await;
    });

    Ok((pc, sdp))
}
