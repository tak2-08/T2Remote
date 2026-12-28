//! One WebRTC viewer: H.264 track out, input data channel in.

use std::{
    error::Error,
    net::{IpAddr, Ipv4Addr},
    sync::{atomic::Ordering, Arc},
};

use tokio::sync::{broadcast::error::RecvError, mpsc, watch};
use webrtc::{
    api::{
        interceptor_registry::register_default_interceptors,
        media_engine::{MediaEngine, MIME_TYPE_H264},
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

use crate::{display, input, video::Hub};

/// Keeps the viewer count correct however the streaming task ends.
struct Viewer(Arc<Hub>);

impl Drop for Viewer {
    fn drop(&mut self) {
        self.0.viewers.fetch_sub(1, Ordering::SeqCst);
    }
}

pub async fn answer(
    hub: Arc<Hub>,
    offer: String,
    lan_ip: Ipv4Addr,
    mut stop: watch::Receiver<u64>,
) -> Result<(Arc<RTCPeerConnection>, String), Box<dyn Error + Send + Sync>> {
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

    pc.on_data_channel(Box::new(move |channel| {
        let (reply, mut replies) = mpsc::unbounded_channel::<String>();
        // Weak: the channel owns the handler that owns `reply`.
        let weak = Arc::downgrade(&channel);
        tokio::spawn(async move {
            while let Some(text) = replies.recv().await {
                let Some(channel) = weak.upgrade() else { break };
                if channel.send_text(text).await.is_err() {
                    break;
                }
            }
        });
        channel.on_message(Box::new(move |message| {
            input::handle(&message.data, &reply, session);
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
