use std::fs;
use sysinfo::System;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RamTier {
    Mb512,
    Gb1,
    Gb2,
    Gb4,
    Gb6,
    Gb8,
    Gb12,
    Gb16,
    Gb24Plus,
}

impl RamTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Mb512 => "512MB",
            Self::Gb1 => "1GB",
            Self::Gb2 => "2GB",
            Self::Gb4 => "4GB",
            Self::Gb6 => "6GB",
            Self::Gb8 => "8GB",
            Self::Gb12 => "12GB",
            Self::Gb16 => "16GB",
            Self::Gb24Plus => "24GB+",
        }
    }

    pub fn from_env_override(val: &str) -> Option<Self> {
        match val.trim().to_ascii_lowercase().as_str() {
            "512mb" | "small" | "nano" | "micro" => Some(Self::Mb512),
            "1gb" | "medium" => Some(Self::Gb1),
            "2gb" | "high" => Some(Self::Gb2),
            "4gb" => Some(Self::Gb4),
            "6gb" => Some(Self::Gb6),
            "8gb" | "server" => Some(Self::Gb8),
            "12gb" => Some(Self::Gb12),
            "16gb" => Some(Self::Gb16),
            "24gb+" | "24gb" => Some(Self::Gb24Plus),
            _ => None,
        }
    }

    pub fn from_ram_mb(ram_mb: u64) -> Self {
        if ram_mb < 768 {
            Self::Mb512
        } else if ram_mb < 1536 {
            Self::Gb1
        } else if ram_mb < 2800 {
            Self::Gb2
        } else if ram_mb < 4800 {
            Self::Gb4
        } else if ram_mb < 6800 {
            Self::Gb6
        } else if ram_mb < 10_000 {
            Self::Gb8
        } else if ram_mb < 14_000 {
            Self::Gb12
        } else if ram_mb < 20_000 {
            Self::Gb16
        } else {
            Self::Gb24Plus
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResourceProfile {
    pub tier: RamTier,
    pub label: &'static str,
    pub detected_ram_mb: u64,
    pub ram_detection_source: &'static str,
    pub reserved_ram_mb: u64,
    pub emergency_reserve_mb: u64,
    pub global_concurrent_limit: usize,
    pub normal_task_limit: usize,
    pub admin_or_premium_task_limit: usize,
    pub max_concurrent_per_user: usize,
    pub max_concurrent_per_chat: usize,
    pub max_concurrent_downloads: usize,
    pub max_concurrent_uploads: usize,
    pub max_concurrent_probes: usize,
    pub audio_encode_parallel_limit: usize,
    pub ffmpeg_max_processes: usize,
    pub dl_max_workers: usize,
    pub dl_default_workers: usize,
    pub dl_global_workers: usize,
    pub dl_max_sessions_per_dc: usize,
    pub dl_max_heavy_jobs: usize,
    pub dl_native_concurrency: usize,
    pub upload_workers: usize,
    pub workers: usize,
    pub concurrent_transmissions: usize,
    pub edit_api_concurrency: usize,
    pub send_api_concurrency: usize,
    pub edit_worker_count: usize,
}

pub fn detect_container_ram_limit_mb() -> Option<u64> {
    if let Ok(raw) = fs::read_to_string("/sys/fs/cgroup/memory.max") {
        let trimmed = raw.trim();
        if trimmed != "max"
            && let Ok(bytes) = trimmed.parse::<u64>()
            && (128 * 1024 * 1024..1024 * 1024 * 1024 * 1024).contains(&bytes)
        {
            return Some(bytes / (1024 * 1024));
        }
    }

    if let Ok(raw) = fs::read_to_string("/sys/fs/cgroup/memory/memory.limit_in_bytes")
        && let Ok(bytes) = raw.trim().parse::<u64>()
        && (128 * 1024 * 1024..1000 * 1024 * 1024 * 1024).contains(&bytes)
    {
        return Some(bytes / (1024 * 1024));
    }

    None
}

pub fn detect_system_ram_mb() -> (u64, &'static str) {
    if let Some(limit_mb) = detect_container_ram_limit_mb()
        && limit_mb >= 256
    {
        return (limit_mb, "cgroup container memory limit");
    }

    let mut sys = System::new();
    sys.refresh_memory();
    let total_mb = sys.total_memory() / (1024 * 1024);
    if total_mb >= 256 {
        return (total_mb, "sysinfo.total_memory");
    }

    (2048, "conservative fallback default")
}

pub fn build_profile(tier_override: Option<&str>) -> ResourceProfile {
    let (detected_ram_mb, ram_detection_source) = detect_system_ram_mb();
    let tier = tier_override
        .and_then(RamTier::from_env_override)
        .unwrap_or_else(|| RamTier::from_ram_mb(detected_ram_mb));

    match tier {
        RamTier::Mb512 => ResourceProfile {
            tier,
            label: "512 MB VPS Survival Profile (Strict Minimal)",
            detected_ram_mb,
            ram_detection_source,
            reserved_ram_mb: 256,
            emergency_reserve_mb: 64,
            global_concurrent_limit: 10,
            normal_task_limit: 2,
            admin_or_premium_task_limit: 3,
            max_concurrent_per_user: 2,
            max_concurrent_per_chat: 3,
            max_concurrent_downloads: 2,
            max_concurrent_uploads: 2,
            max_concurrent_probes: 2,
            audio_encode_parallel_limit: 1,
            ffmpeg_max_processes: 1,
            dl_max_workers: 2,
            dl_default_workers: 2,
            dl_global_workers: 4,
            dl_max_sessions_per_dc: 1,
            dl_max_heavy_jobs: 1,
            dl_native_concurrency: 2,
            upload_workers: 3,
            workers: 8,
            concurrent_transmissions: 2,
            edit_api_concurrency: 4,
            send_api_concurrency: 4,
            edit_worker_count: 4,
        },
        RamTier::Gb1 => ResourceProfile {
            tier,
            label: "1 GB VPS Profile (Bounded Production)",
            detected_ram_mb,
            ram_detection_source,
            reserved_ram_mb: 640,
            emergency_reserve_mb: 96,
            global_concurrent_limit: 25,
            normal_task_limit: 2,
            admin_or_premium_task_limit: 3,
            max_concurrent_per_user: 2,
            max_concurrent_per_chat: 3,
            max_concurrent_downloads: 5,
            max_concurrent_uploads: 5,
            max_concurrent_probes: 4,
            audio_encode_parallel_limit: 1,
            ffmpeg_max_processes: 1,
            dl_max_workers: 3,
            dl_default_workers: 2,
            dl_global_workers: 8,
            dl_max_sessions_per_dc: 1,
            dl_max_heavy_jobs: 2,
            dl_native_concurrency: 4,
            upload_workers: 4,
            workers: 12,
            concurrent_transmissions: 4,
            edit_api_concurrency: 6,
            send_api_concurrency: 6,
            edit_worker_count: 6,
        },
        RamTier::Gb2 => ResourceProfile {
            tier,
            label: "2 GB VPS Profile (Strict Low-Footprint)",
            detected_ram_mb,
            ram_detection_source,
            reserved_ram_mb: 1536,
            emergency_reserve_mb: 128,
            global_concurrent_limit: 50,
            normal_task_limit: 2,
            admin_or_premium_task_limit: 3,
            max_concurrent_per_user: 2,
            max_concurrent_per_chat: 3,
            max_concurrent_downloads: 10,
            max_concurrent_uploads: 10,
            max_concurrent_probes: 6,
            audio_encode_parallel_limit: 1,
            ffmpeg_max_processes: 2,
            dl_max_workers: 4,
            dl_default_workers: 3,
            dl_global_workers: 12,
            dl_max_sessions_per_dc: 1,
            dl_max_heavy_jobs: 2,
            dl_native_concurrency: 6,
            upload_workers: 6,
            workers: 16,
            concurrent_transmissions: 6,
            edit_api_concurrency: 8,
            send_api_concurrency: 6,
            edit_worker_count: 8,
        },
        RamTier::Gb4 => ResourceProfile {
            tier,
            label: "4 GB VPS Profile (Balanced Performance)",
            detected_ram_mb,
            ram_detection_source,
            reserved_ram_mb: 3072,
            emergency_reserve_mb: 256,
            global_concurrent_limit: 50,
            normal_task_limit: 2,
            admin_or_premium_task_limit: 3,
            max_concurrent_per_user: 2,
            max_concurrent_per_chat: 3,
            max_concurrent_downloads: 20,
            max_concurrent_uploads: 20,
            max_concurrent_probes: 12,
            audio_encode_parallel_limit: 2,
            ffmpeg_max_processes: 3,
            dl_max_workers: 6,
            dl_default_workers: 4,
            dl_global_workers: 24,
            dl_max_sessions_per_dc: 1,
            dl_max_heavy_jobs: 4,
            dl_native_concurrency: 10,
            upload_workers: 10,
            workers: 32,
            concurrent_transmissions: 12,
            edit_api_concurrency: 16,
            send_api_concurrency: 12,
            edit_worker_count: 16,
        },
        RamTier::Gb6 => ResourceProfile {
            tier,
            label: "6 GB VPS Profile (High Throughput)",
            detected_ram_mb,
            ram_detection_source,
            reserved_ram_mb: 4608,
            emergency_reserve_mb: 384,
            global_concurrent_limit: 50,
            normal_task_limit: 2,
            admin_or_premium_task_limit: 3,
            max_concurrent_per_user: 2,
            max_concurrent_per_chat: 3,
            max_concurrent_downloads: 30,
            max_concurrent_uploads: 30,
            max_concurrent_probes: 18,
            audio_encode_parallel_limit: 3,
            ffmpeg_max_processes: 4,
            dl_max_workers: 8,
            dl_default_workers: 6,
            dl_global_workers: 36,
            dl_max_sessions_per_dc: 1,
            dl_max_heavy_jobs: 6,
            dl_native_concurrency: 16,
            upload_workers: 12,
            workers: 48,
            concurrent_transmissions: 18,
            edit_api_concurrency: 24,
            send_api_concurrency: 18,
            edit_worker_count: 24,
        },
        RamTier::Gb8 => ResourceProfile {
            tier,
            label: "8 GB VPS Profile (Multi-Stream Pro)",
            detected_ram_mb,
            ram_detection_source,
            reserved_ram_mb: 6144,
            emergency_reserve_mb: 512,
            global_concurrent_limit: 50,
            normal_task_limit: 2,
            admin_or_premium_task_limit: 3,
            max_concurrent_per_user: 2,
            max_concurrent_per_chat: 3,
            max_concurrent_downloads: 50,
            max_concurrent_uploads: 50,
            max_concurrent_probes: 24,
            audio_encode_parallel_limit: 4,
            ffmpeg_max_processes: 6,
            dl_max_workers: 10,
            dl_default_workers: 8,
            dl_global_workers: 64,
            dl_max_sessions_per_dc: 1,
            dl_max_heavy_jobs: 8,
            dl_native_concurrency: 24,
            upload_workers: 24,
            workers: 64,
            concurrent_transmissions: 24,
            edit_api_concurrency: 32,
            send_api_concurrency: 24,
            edit_worker_count: 32,
        },
        RamTier::Gb12 => ResourceProfile {
            tier,
            label: "12 GB VPS Profile (Enterprise Scale)",
            detected_ram_mb,
            ram_detection_source,
            reserved_ram_mb: 9216,
            emergency_reserve_mb: 768,
            global_concurrent_limit: 50,
            normal_task_limit: 2,
            admin_or_premium_task_limit: 3,
            max_concurrent_per_user: 2,
            max_concurrent_per_chat: 3,
            max_concurrent_downloads: 50,
            max_concurrent_uploads: 50,
            max_concurrent_probes: 32,
            audio_encode_parallel_limit: 6,
            ffmpeg_max_processes: 8,
            dl_max_workers: 12,
            dl_default_workers: 8,
            dl_global_workers: 64,
            dl_max_sessions_per_dc: 1,
            dl_max_heavy_jobs: 12,
            dl_native_concurrency: 32,
            upload_workers: 20,
            workers: 96,
            concurrent_transmissions: 32,
            edit_api_concurrency: 48,
            send_api_concurrency: 36,
            edit_worker_count: 48,
        },
        RamTier::Gb16 => ResourceProfile {
            tier,
            label: "16 GB Extreme Profile (Max Performance / Node)",
            detected_ram_mb,
            ram_detection_source,
            reserved_ram_mb: ((detected_ram_mb as f64 * 0.80) as u64).clamp(12_000, 16_384),
            emergency_reserve_mb: 1024,
            global_concurrent_limit: 60,
            normal_task_limit: 2,
            admin_or_premium_task_limit: 3,
            max_concurrent_per_user: 2,
            max_concurrent_per_chat: 3,
            max_concurrent_downloads: 60,
            max_concurrent_uploads: 60,
            max_concurrent_probes: 40,
            audio_encode_parallel_limit: 8,
            ffmpeg_max_processes: 10,
            dl_max_workers: 16,
            dl_default_workers: 10,
            dl_global_workers: 80,
            dl_max_sessions_per_dc: 1,
            dl_max_heavy_jobs: 16,
            dl_native_concurrency: 40,
            upload_workers: 24,
            workers: 128,
            concurrent_transmissions: 40,
            edit_api_concurrency: 64,
            send_api_concurrency: 48,
            edit_worker_count: 64,
        },
        RamTier::Gb24Plus => ResourceProfile {
            tier,
            label: "24 GB+ Dedicated High-Throughput Profile",
            detected_ram_mb,
            ram_detection_source,
            reserved_ram_mb: ((detected_ram_mb as f64 * 0.82) as u64).clamp(18_000, 32_768),
            emergency_reserve_mb: 1536,
            global_concurrent_limit: 80,
            normal_task_limit: 2,
            admin_or_premium_task_limit: 3,
            max_concurrent_per_user: 2,
            max_concurrent_per_chat: 3,
            max_concurrent_downloads: 64,
            max_concurrent_uploads: 64,
            max_concurrent_probes: 48,
            audio_encode_parallel_limit: 8,
            ffmpeg_max_processes: 12,
            dl_max_workers: 16,
            dl_default_workers: 12,
            dl_global_workers: 96,
            dl_max_sessions_per_dc: 2,
            dl_max_heavy_jobs: 16,
            dl_native_concurrency: 48,
            upload_workers: 24,
            workers: 128,
            concurrent_transmissions: 48,
            edit_api_concurrency: 64,
            send_api_concurrency: 48,
            edit_worker_count: 64,
        },
    }
}
