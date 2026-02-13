use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use crossbeam_channel::{bounded, Receiver, Sender};

const SAMPLE_RATE: u32 = 48000;
const CHANNELS: u16 = 1;
const BUFFER_SIZE: usize = 960; // 20ms at 48kHz

#[derive(Parser)]
#[command(name = "p2p-voice-chat")]
#[command(about = "Peer-to-peer voice chat application", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start as a listener (server mode)
    Listen {
        /// Port to listen on
        #[arg(short, long, default_value = "9001")]
        port: u16,
    },
    /// Connect to a peer (client mode)
    Connect {
        /// Address to connect to (e.g., 192.168.1.100:9001)
        address: String,
        
        /// Local port to bind to
        #[arg(short, long, default_value = "9002")]
        port: u16,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Listen { port } => {
            println!("🎤 Starting P2P Voice Chat in LISTEN mode on port {}", port);
            println!("Waiting for incoming connection...");
            run_listener(port)?;
        }
        Commands::Connect { address, port } => {
            println!("🎤 Starting P2P Voice Chat in CONNECT mode");
            println!("Connecting to: {}", address);
            println!("Local port: {}", port);
            run_connector(&address, port)?;
        }
    }

    Ok(())
}

fn run_listener(port: u16) -> Result<()> {
    let local_addr = format!("0.0.0.0:{}", port);
    let socket = UdpSocket::bind(&local_addr)
        .with_context(|| format!("Failed to bind to {}", local_addr))?;
    
    println!("📡 Listening on {}", local_addr);
    
    // Wait for first packet to establish peer
    let mut buf = [0u8; BUFFER_SIZE * 2];
    let (_, peer_addr) = socket.recv_from(&mut buf)
        .context("Failed to receive initial packet")?;
    
    println!("✅ Connected to peer: {}", peer_addr);
    
    run_voice_chat(socket, Some(peer_addr))
}

fn run_connector(peer_addr: &str, local_port: u16) -> Result<()> {
    let local_addr = format!("0.0.0.0:{}", local_port);
    let socket = UdpSocket::bind(&local_addr)
        .with_context(|| format!("Failed to bind to {}", local_addr))?;
    
    let peer: SocketAddr = peer_addr.parse()
        .with_context(|| format!("Invalid peer address: {}", peer_addr))?;
    
    // Send initial packet to establish connection
    socket.send_to(&[0u8; 1], peer)
        .context("Failed to send initial packet")?;
    
    println!("✅ Connected to peer: {}", peer);
    
    run_voice_chat(socket, Some(peer))
}

fn run_voice_chat(socket: UdpSocket, peer_addr: Option<SocketAddr>) -> Result<()> {
    socket.set_nonblocking(true)
        .context("Failed to set socket to non-blocking")?;
    
    let socket = Arc::new(socket);
    let peer_addr = Arc::new(parking_lot::RwLock::new(peer_addr));
    
    // Channels for audio data
    let (tx_send, rx_send): (Sender<Vec<i16>>, Receiver<Vec<i16>>) = bounded(10);
    let (tx_recv, rx_recv): (Sender<Vec<i16>>, Receiver<Vec<i16>>) = bounded(10);
    
    // Start network sender thread
    let socket_clone = Arc::clone(&socket);
    let peer_addr_clone = Arc::clone(&peer_addr);
    std::thread::spawn(move || {
        network_sender(socket_clone, peer_addr_clone, rx_send);
    });
    
    // Start network receiver thread
    let socket_clone = Arc::clone(&socket);
    let peer_addr_clone = Arc::clone(&peer_addr);
    std::thread::spawn(move || {
        network_receiver(socket_clone, peer_addr_clone, tx_recv);
    });
    
    // Start audio input
    let audio_input_handle = std::thread::spawn(move || {
        audio_input(tx_send)
    });
    
    // Start audio output (runs in main thread)
    audio_output(rx_recv)?;
    
    audio_input_handle.join().unwrap()?;
    
    Ok(())
}

fn audio_input(tx: Sender<Vec<i16>>) -> Result<()> {
    let host = cpal::default_host();
    let input_device = host.default_input_device()
        .context("No input device available")?;
    
    println!("🎤 Input device: {}", input_device.name()?);
    
    let config = cpal::StreamConfig {
        channels: CHANNELS,
        sample_rate: cpal::SampleRate(SAMPLE_RATE),
        buffer_size: cpal::BufferSize::Fixed(BUFFER_SIZE as u32),
    };
    
    let err_fn = |err| eprintln!("Audio input error: {}", err);
    
    let stream = input_device.build_input_stream(
        &config,
        move |data: &[f32], _: &cpal::InputCallbackInfo| {
            // Convert f32 samples to i16
            let samples: Vec<i16> = data.iter()
                .map(|&sample| (sample * i16::MAX as f32) as i16)
                .collect();
            
            // Send to network thread (non-blocking)
            let _ = tx.try_send(samples);
        },
        err_fn,
        None,
    )?;
    
    stream.play()?;
    
    println!("✅ Audio input started");
    
    // Keep the stream alive
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

fn audio_output(rx: Receiver<Vec<i16>>) -> Result<()> {
    let host = cpal::default_host();
    let output_device = host.default_output_device()
        .context("No output device available")?;
    
    println!("🔊 Output device: {}", output_device.name()?);
    
    let config = cpal::StreamConfig {
        channels: CHANNELS,
        sample_rate: cpal::SampleRate(SAMPLE_RATE),
        buffer_size: cpal::BufferSize::Fixed(BUFFER_SIZE as u32),
    };
    
    let err_fn = |err| eprintln!("Audio output error: {}", err);
    
    let stream = output_device.build_output_stream(
        &config,
        move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
            // Try to get samples from network thread
            if let Ok(samples) = rx.try_recv() {
                for (i, sample) in samples.iter().enumerate() {
                    if i < data.len() {
                        data[i] = (*sample as f32) / (i16::MAX as f32);
                    }
                }
                // Fill remaining with silence
                for i in samples.len()..data.len() {
                    data[i] = 0.0;
                }
            } else {
                // No data available, output silence
                for sample in data.iter_mut() {
                    *sample = 0.0;
                }
            }
        },
        err_fn,
        None,
    )?;
    
    stream.play()?;
    
    println!("✅ Audio output started");
    println!("\n🎉 Voice chat is active! Speak into your microphone.");
    println!("Press Ctrl+C to quit.\n");
    
    // Keep the stream alive
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

fn network_sender(
    socket: Arc<UdpSocket>,
    peer_addr: Arc<parking_lot::RwLock<Option<SocketAddr>>>,
    rx: Receiver<Vec<i16>>,
) {
    loop {
        if let Ok(samples) = rx.recv() {
            // Convert i16 samples to bytes
            let mut bytes = Vec::with_capacity(samples.len() * 2);
            for sample in samples {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
            
            // Send to peer
            if let Some(addr) = *peer_addr.read() {
                if let Err(e) = socket.send_to(&bytes, addr) {
                    eprintln!("Failed to send audio data: {}", e);
                }
            }
        }
    }
}

fn network_receiver(
    socket: Arc<UdpSocket>,
    peer_addr: Arc<parking_lot::RwLock<Option<SocketAddr>>>,
    tx: Sender<Vec<i16>>,
) {
    let mut buf = [0u8; BUFFER_SIZE * 2];
    
    loop {
        match socket.recv_from(&mut buf) {
            Ok((size, addr)) => {
                // Update peer address if not set
                {
                    let mut peer = peer_addr.write();
                    if peer.is_none() {
                        *peer = Some(addr);
                        println!("✅ Peer address updated: {}", addr);
                    }
                }
                
                // Convert bytes back to i16 samples
                let mut samples = Vec::with_capacity(size / 2);
                for chunk in buf[..size].chunks_exact(2) {
                    let sample = i16::from_le_bytes([chunk[0], chunk[1]]);
                    samples.push(sample);
                }
                
                // Send to audio output thread
                let _ = tx.try_send(samples);
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // No data available, sleep briefly
                std::thread::sleep(std::time::Duration::from_micros(100));
            }
            Err(e) => {
                eprintln!("Failed to receive audio data: {}", e);
            }
        }
    }
}
