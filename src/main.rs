use sha2::{Sha256, Digest};
use secp256k1::{Secp256k1, SecretKey};
use tiny_keccak::{Hasher, Keccak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use crossbeam_channel::bounded;

const PREFIX: &str = "a1b7c";
const API: &str = "http://52.44.108.84:8084/new/record";
const N: [u8; 32] = [
    0xFF,0xFF,0xFF,0xFF,0xFF,0xFF,0xFF,0xFF,
    0xFF,0xFF,0xFF,0xFF,0xFF,0xFF,0xFF,0xFE,
    0xBA,0xAE,0xDC,0xE6,0xAF,0x48,0xA0,0x3B,
    0xBF,0xD2,0x5E,0x8C,0xD0,0x36,0x41,0x41,
];

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

fn mod_n(hash: &[u8; 32]) -> [u8; 32] {
    let mut r = *hash;
    loop {
        let mut ge = false;
        for i in 0..32 {
            if r[i] > N[i] { ge = true; break; }
            if r[i] < N[i] { break; }
            if i == 31 { ge = true; }
        }
        if !ge { break; }
        let mut b: i16 = 0;
        for i in (0..32).rev() {
            let v = r[i] as i16 - N[i] as i16 - b;
            if v < 0 { r[i] = (v + 256) as u8; b = 1; } else { r[i] = v as u8; b = 0; }
        }
    }
    if r == [0u8; 32] { r[31] = 1; }
    r
}

thread_local! { static SECP: Secp256k1<secp256k1::All> = Secp256k1::new(); }

// Mining wallet = wallet[0] - used for hash generation
fn gen_addr(wallet_bytes: &[u8], s1: u64, s2: u32) -> [u8; 20] {
    let mut inp = [0u8; 64];
    let wl = wallet_bytes.len().min(48);
    inp[..wl].copy_from_slice(&wallet_bytes[..wl]);
    inp[wl..wl+8].copy_from_slice(&s1.to_be_bytes());
    inp[wl+8..wl+12].copy_from_slice(&0u32.to_be_bytes());
    inp[wl+12..wl+16].copy_from_slice(&s2.to_be_bytes());
    let hash: [u8; 32] = Sha256::digest(&inp[..wl+16]).into();
    let pk = mod_n(&hash);
    SECP.with(|secp| {
        let sk = SecretKey::from_slice(&pk).unwrap();
        let pub_key = sk.public_key(secp).serialize_uncompressed();
        let mut keccak = Keccak::v256();
        let mut out = [0u8; 32];
        keccak.update(&pub_key[1..]);
        keccak.finalize(&mut out);
        let mut addr = [0u8; 20];
        addr.copy_from_slice(&out[12..]);
        addr
    })
}

fn has_prefix(a: &[u8; 20]) -> bool {
    hex::encode(&a[..5]).contains(PREFIX)
}

// Submit to ONE wallet
async fn submit_one(client: &reqwest::Client, wallet: &str, s1: u64, s2: u32) -> bool {
    let b = serde_json::json!({"address": wallet, "seed1": s1, "seed2": s2});
    match client.post(API).json(&b).send().await {
        Ok(res) => {
            if let Ok(d) = res.json::<serde_json::Value>().await {
                let r = d.to_string();
                return d["code"] == 0 || d["success"] == true || r.contains("Success");
            }
            false
        }
        Err(_) => false
    }
}

// Submit to ALL wallets in parallel
async fn submit_all(wallets: &[String], s1: u64, s2: u32) -> (u64, u64) {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build().unwrap();
    
    let futures: Vec<_> = wallets.iter().map(|w| {
        let c = client.clone();
        let w = w.clone();
        async move { submit_one(&c, &w, s1, s2).await }
    }).collect();
    
    let results = futures::future::join_all(futures).await;
    let acc = results.iter().filter(|&&r| r).count() as u64;
    let rej = results.len() as u64 - acc;
    (acc, rej)
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("Usage: aibtc-rust <WALLETS_CSV> <WORKER_INDEX>");
        std::process::exit(1);
    }

    // All wallets - submit to ALL of them on each match
    let wallets: Vec<String> = args[1].split(',')
        .map(|w| w.trim().to_string())
        .filter(|w| !w.is_empty())
        .collect();
    
    let worker_idx: usize = args[2].parse().unwrap_or(0);
    
    // Mining wallet = wallet[worker_idx] for hash generation
    let mining_wallet = wallets.get(worker_idx % wallets.len())
        .expect("No wallet found").clone();
    let wb: Vec<u8> = mining_wallet.to_lowercase().bytes().collect();
    
    let nt = num_cpus::get();
    println!("⚡ AIBTC Rust Miner v3.0 - SUBMIT TO ALL");
    println!("🔷 Worker     : {}", worker_idx);
    println!("🔷 Mine with  : {}", &mining_wallet[..10]);
    println!("🔷 Submit to  : {} wallets", wallets.len());
    println!("🔷 Threads    : {}", nt);
    println!("✅ Mining...\n");

    let total    = Arc::new(AtomicU64::new(0));
    let found    = Arc::new(AtomicU64::new(0));
    let accepted = Arc::new(AtomicU64::new(0));
    let rejected = Arc::new(AtomicU64::new(0));

    let (tx, rx) = bounded::<(u64, u32)>(256);
    let start = now_ms();

    for _ in 0..nt {
        let tx = tx.clone();
        let tot = Arc::clone(&total);
        let wb = wb.clone();
        std::thread::spawn(move || {
            let mut rng = rand::thread_rng();
            loop {
                let s1 = now_ms() + rand::Rng::gen_range(&mut rng, 0u64..1_000_000);
                for s2 in 0u32..2_000_000 {
                    let a = gen_addr(&wb, s1, s2);
                    tot.fetch_add(1, Ordering::Relaxed);
                    if has_prefix(&a) { let _ = tx.try_send((s1, s2)); }
                }
            }
        });
    }

    // Stats
    let t2 = Arc::clone(&total);
    let f2 = Arc::clone(&found);
    let a2 = Arc::clone(&accepted);
    let r2 = Arc::clone(&rejected);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(tokio::time::Duration::from_secs(15)).await;
            let h = t2.load(Ordering::Relaxed);
            let hps = h as f64 / ((now_ms() - start) as f64 / 1000.0);
            let s = if hps >= 1e6 { format!("{:.2} MH/s", hps/1e6) }
                    else { format!("{:.1} KH/s", hps/1e3) };
            println!("⛏️  {} | {} | Found:{} | ✓{} | ✗{}",
                h, s,
                f2.load(Ordering::Relaxed),
                a2.load(Ordering::Relaxed),
                r2.load(Ordering::Relaxed)
            );
        }
    });

    // Submit loop - kayb3t l kol wallets
    while let Ok((s1, s2)) = rx.recv() {
        found.fetch_add(1, Ordering::Relaxed);
        println!("\n🎯 MATCH! Submitting to {} wallets...", wallets.len());
        let (acc, rej) = submit_all(&wallets, s1, s2).await;
        accepted.fetch_add(acc, Ordering::Relaxed);
        rejected.fetch_add(rej, Ordering::Relaxed);
        println!("📊 ✓{} ✗{} (total ✓{})", acc, rej, accepted.load(Ordering::Relaxed));
    }
}
