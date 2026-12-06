use std::env;
use std::fmt::Write;
use std::fs;
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    openproxy_build_guards::verify_src_guards();
    let Some(out_dir) = env::var_os("OUT_DIR") else {
        return Err("OUT_DIR not set".into());
    };
    let Ok(manifest_dir) = env::var("CARGO_MANIFEST_DIR") else {
        return Err("CARGO_MANIFEST_DIR not set".into());
    };
    let migrations_dir = Path::new(&manifest_dir).join("migrations");

    println!("cargo:rerun-if-changed=migrations");
    // The payments subsystem ships DISABLED: without the `payments` feature
    // the money migrations are not embedded at all, so a public build neither
    // creates nor knows the money tables. This is an explicit allow-list of
    // money migration versions — every new migration that only makes sense
    // with payments must be added here (and ideally carries `credit`/`plan`
    // in its file name).
    let payments = env::var_os("CARGO_FEATURE_PAYMENTS").is_some();
    // 110 api_key_quotas · 111 credits · 112 packages · 113 tiers ·
    // 114 live tier link · 115 plan tiers · 117 plan quota windows ·
    // 118 plan grant · 121 checkout resilience · 122 receipt binding ·
    // 123 checkout replay target · 124 credit reservations ·
    // 126 credit key-kind backfill · 130 tier stock · 131 minted-key TTL ·
    // 152 credit watcher checkpoint.
    const PAYMENTS_ONLY_MIGRATIONS: &[i64] = &[
        110, 111, 112, 113, 114, 115, 117, 118, 121, 122, 123, 124, 126, 127, 130, 131, 152,
    ];
    let mut entries = Vec::new();

    if migrations_dir.exists() {
        for entry in fs::read_dir(&migrations_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("sql") {
                let filename = entry.file_name().to_string_lossy().to_string();
                let Some(stem) = filename.strip_suffix(".sql") else {
                    continue;
                };
                let Some((ver_str, _rest)) = stem.split_once('_') else {
                    continue;
                };
                let Ok(version) = ver_str.parse::<i64>() else {
                    continue;
                };
                if !payments && PAYMENTS_ONLY_MIGRATIONS.contains(&version) {
                    continue;
                }
                entries.push((version, stem.to_string(), filename));
            }
        }
    }

    entries.sort_by_key(|(ver, _, _)| *ver);

    let mut hash: u64 = 0xcbf29ce484222325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x100000001b3);
        }
    };
    mix(
        &mut hash,
        if payments {
            b"payments=1"
        } else {
            b"payments=0"
        },
    );
    for (version, name, filename) in &entries {
        mix(&mut hash, &version.to_le_bytes());
        mix(&mut hash, b"\0");
        mix(&mut hash, name.as_bytes());
        mix(&mut hash, b"\0");
        let sql_bytes = fs::read(migrations_dir.join(filename))?;
        mix(&mut hash, &sql_bytes);
        mix(&mut hash, b"\0");
    }
    let mut generated =
        format!("pub(crate) const MIGRATIONS_FINGERPRINT: &str = \"{hash:016x}\";\n");
    generated.push_str("const MIGRATIONS: &[Migration] = &[\n");

    for (version, name, filename) in &entries {
        let _ = write!(
            &mut generated,
            "    Migration {{\n        version: {version},\n        name: \"{name}\",\n        sql: include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/migrations/{filename}\")),\n    }},\n"
        );
    }

    generated.push_str("];\n");

    let dest_path = Path::new(&out_dir).join("migrations_generated.rs");
    fs::write(&dest_path, generated)?;
    Ok(())
}
