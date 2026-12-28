//! A starting point for a pack on this machine: the settings Basalt leaves to the user, each with its reason.
//!
//! Basalt sizes the expert cache, the experts kept in RAM and the CPU pool by itself; what it asks of the user is
//! the context, the KV format and where the big tables live. The figures here are estimates from the release's own
//! documentation, to be confirmed by a start and a benchmark.

use crate::sys::Live;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;

#[derive(Serialize)]
pub struct Item {
    pub key: &'static str,
    pub value: Value,
    pub why: String,
}

#[derive(Serialize, Default)]
pub struct Suggestion {
    pub model: Option<String>,
    pub items: Vec<Item>,
    pub remarks: Vec<String>,
    pub warnings: Vec<String>,
    pub facts: Value,
}

const GIB: f64 = 1_073_741_824.0;
/// KV cache of Qwen4-35B-A3B at 262,144 tokens, in GiB, as the release's README lists it.
const QWEN4_KV_256K: [(&str, f64); 6] = [
    ("fp16", 5.44),
    ("int8", 3.01),
    ("nvfp4", 1.85),
    ("q4_0", 1.85),
    ("k8v4", 2.44),
    ("k8v5", 2.71),
];
/// Models with an n-gram table (the ple-io setting) and models that take kv-resident, as the settings' own text names them.
const NGRAM: [&str; 3] = ["Qwen4-35B-A3B", "DeepSeek-V4.1-Flash", "Hy4-flash"];
const KV_RESIDENT: [&str; 3] = ["Qwen3.8-Flash-Next", "Qwen4-35B-A3B", "Qwen3.8-27B"];

/// The catalog entry whose id the pack's file name carries; the longest id wins.
fn find_model<'a>(catalog: &'a Value, file_name: &str) -> Option<&'a Value> {
    let name = file_name.to_ascii_lowercase();
    catalog["models"]
        .as_array()?
        .iter()
        .filter(|m| {
            m["id"]
                .as_str()
                .is_some_and(|id| name.contains(&id.to_ascii_lowercase()))
        })
        .max_by_key(|m| m["id"].as_str().map_or(0, str::len))
}

/// Muse Glimmer 1.5 on one card, as its guide sets it (docs/models/museglimmer.md): the loader keeps the layers that
/// fit beside the context and streams the others from pinned RAM, so the context is not what the card limits.
fn muse_glimmer(s: &mut Suggestion, vram: f64, wanted_context: Option<u64>, max_context: u64) {
    let context = wanted_context.unwrap_or(262_144).min(max_context);
    s.items.push(Item {
        key: "max-context",
        value: json!(context),
        why: match wanted_context {
            Some(_) => tr!("The context you asked for.", "Le contexte que vous avez demandé."),
            None => tr!("The context the model's guide measures on a 16 GiB card; layers that do not fit next to the context are read from locked RAM.", "Le contexte que le guide du modèle mesure sur une carte de 16 Gio; les couches qui ne tiennent pas à côté du contexte sont lues depuis la RAM verrouillée."),
        },
    });
    let compact = vram >= 14.0;
    s.items.push(Item {
        key: "kv",
        value: json!(if compact { "nvfp4" } else { "fp8" }),
        why: if compact {
            tr!("Model guide, 16 GiB card: nvfp4 frees ≈0.76 GiB at 256K, i.e. three more layers on the card, for quality close to int8.", "Guide du modèle, carte de 16 Gio: nvfp4 libère ≈0,76 Gio à 256K, soit trois couches de plus sur la carte, pour une qualité proche d'int8.")
        } else {
            tr!("Model guide, 12 or 8 GiB card: fp8 (or int8) keeps the locked RAM smaller.", "Guide du modèle, carte de 12 ou 8 Gio: fp8 (ou int8) garde la RAM verrouillée plus petite.")
        },
    });
    s.items.push(Item {
        key: "vram-reserve-mib",
        value: json!(0),
        why: tr!("Model guide: no extra reserve (Basalt keeps its 256 MiB floor on Windows). Measured on this PC: with a 700 MiB reserve, 262,144 tokens are refused; with 0, the model loads.", "Guide du modèle: sans réserve en plus (Basalt garde son plancher de 256 Mio sous Windows). Mesuré sur ce PC: avec 700 Mio de réserve, 262 144 tokens sont refusés; avec 0, le modèle charge."),
    });
    s.remarks.push(tr!("If the start is refused because of the context, \"kv-resident auto\" lets the KV of the global layers spill into RAM, at the cost of speed; otherwise lower max-context.", "Si le démarrage est refusé pour le contexte, « kv-resident auto » laisse déborder le KV des couches globales en RAM, au prix de la vitesse; sinon réduisez max-context."));
    s.remarks.push(tr!("Without a drafter (spec 0) this model is much slower as soon as layers are read from RAM: keep the drafter.", "Sans drafter (spec 0) ce modèle est bien plus lent dès que des couches sont lues depuis la RAM: gardez le drafter."));
    s.remarks.push(tr!("Settings taken from Basalt's guide for this model; the real speed shows in the log after a request.", "Réglages repris du guide de Basalt pour ce modèle; la vitesse réelle se lit dans le journal après une requête."));
}

/// The suggestion, less the settings this pack's engine does not take (the release's flag table says which).
pub fn suggest(
    basalt_dir: &Path,
    pack: &Path,
    wanted_context: Option<u64>,
    live: &Live,
    basalt_running: bool,
) -> Suggestion {
    let mut s = draft(basalt_dir, pack, wanted_context, live, basalt_running);
    let name = pack
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let (Some(engine), Some(table)) = (
        crate::flags::engine_of(&name),
        crate::flags::FlagTable::load(basalt_dir),
    ) {
        let (keep, dropped): (Vec<Item>, Vec<Item>) = s
            .items
            .into_iter()
            .partition(|it| table.accepts(it.key, engine) != Some(false));
        s.items = keep;
        for it in dropped {
            s.remarks.insert(0, tr!("\"{}\" is not suggested: this model (engine {engine}) does not take this setting and would refuse to start with it.", "« {} » n'est pas proposé: ce modèle (moteur {engine}) ne prend pas ce réglage et refuserait de démarrer avec.", it.key));
        }
    }
    s
}

fn draft(
    basalt_dir: &Path,
    pack: &Path,
    wanted_context: Option<u64>,
    live: &Live,
    basalt_running: bool,
) -> Suggestion {
    let mut s = Suggestion::default();
    let pack_gib = std::fs::metadata(pack)
        .map(|m| m.len() as f64 / GIB)
        .unwrap_or(0.0);
    let gpu = live.gpus.first();
    let vram = gpu.map_or(0.0, |g| g.mem_total_mib as f64 / 1024.0);
    // With Basalt stopped, what the card already holds belongs to the desktop and other programs.
    let others = if basalt_running {
        0.0
    } else {
        gpu.map_or(0.0, |g| g.mem_used_mib as f64 / 1024.0)
    };
    let ram = live.ram_total_mib as f64 / 1024.0;
    // Windows charges page-locked RAM to the commit charge; Basalt caps its locked arena at 45 % of the RAM there.
    let lockable = if cfg!(windows) {
        ram * 0.45
    } else {
        (ram - 6.0).max(0.0)
    };
    s.facts = json!({ "vram_gib": vram, "vram_others_gib": others, "ram_gib": ram, "ram_lockable_gib": lockable, "pack_gib": pack_gib });
    if vram == 0.0 || ram == 0.0 {
        s.warnings.push(tr!(
            "Machine unreadable (nvidia-smi or the memory is not responding): no suggestion.",
            "Machine illisible (nvidia-smi ou la mémoire ne répondent pas): aucune suggestion."
        ));
        return s;
    }
    let file_name = pack
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let catalog: Value =
        std::fs::read_to_string(basalt_dir.join("docs").join("models").join("models.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
    let Some(model) = find_model(&catalog, &file_name) else {
        s.remarks.push(tr!("\"{file_name}\" matches no model in this Basalt version's catalogue: no model-specific recommendation. Basalt's defaults (context 8,192, KV fp16) are cautious; raise the context as you need.", "« {file_name} » ne correspond à aucun modèle du catalogue de cette version de Basalt: pas de recommandation propre au modèle. Les valeurs par défaut de Basalt (contexte 8 192, KV fp16) sont prudentes; augmentez le contexte selon vos besoins."));
        return s;
    };
    let id = model["id"].as_str().unwrap_or_default().to_string();
    s.model = Some(model["name"].as_str().unwrap_or(&id).to_string());
    if id.starts_with("Muse-Glimmer") {
        muse_glimmer(
            &mut s,
            vram,
            wanted_context,
            model["maxContext"].as_u64().unwrap_or(1_048_576),
        );
        return s;
    }
    let experts_in_ram = model["expertsInRam"].as_bool().unwrap_or(false);
    let max_context = model["maxContext"].as_u64().unwrap_or(262_144);
    let rec_kv: Vec<&str> = model["recommend"]["kv"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let rec_ctx = model["recommend"]["context"].as_u64().unwrap_or(131_072);

    // Context.
    let small_card = vram < 13.0;
    let context = match wanted_context {
        Some(c) if c > max_context => {
            s.warnings.push(tr!(
                "Requested context {c} is above the model's maximum: lowered to {max_context}.",
                "Contexte demandé {c} au-delà du maximum du modèle: ramené à {max_context}."
            ));
            max_context
        }
        Some(c) => c,
        None if small_card => rec_ctx.min(65_536),
        None => rec_ctx.min(max_context),
    };
    s.items.push(Item {
        key: "max-context",
        value: json!(context),
        why: match wanted_context {
            Some(_) => tr!("The context you asked for.", "Le contexte que vous avez demandé."),
            None if small_card => tr!("{vram:.0} GiB card: Basalt's docs advise 65,536 on a low-VRAM card.", "Carte de {vram:.0} Gio: la doc de Basalt conseille 65 536 sur une carte à faible VRAM."),
            None => tr!("Context recommended by Basalt's docs for this model (its maximum is {max_context}).", "Contexte recommandé par la doc de Basalt pour ce modèle (son maximum est {max_context})."),
        },
    });

    // KV format: the compact one on a card where every GiB taken by the KV is one the experts lose.
    let tight = vram < 20.0;
    let kv = if tight && rec_kv.contains(&"nvfp4") {
        Some("nvfp4")
    } else {
        rec_kv.first().copied()
    };
    if let Some(kv) = kv {
        let why = if tight && kv == "nvfp4" && rec_kv.first() != Some(&"nvfp4") {
            tr!(
                "Of the formats recommended for this model ({}), the most compact: on {vram:.0} GiB, the VRAM the KV gives back goes to the expert cache. \"{}\" keeps more precision at the cost of more VRAM.",
                "Parmi les formats recommandés pour ce modèle ({}), le plus compact: sur {vram:.0} Gio, la VRAM rendue par le KV va au cache d'experts. « {} » garde plus de précision au prix de plus de VRAM.",
                rec_kv.join(", "),
                rec_kv[0]
            )
        } else {
            tr!(
                "Format recommended by Basalt's docs for this model ({}).",
                "Format recommandé par la doc de Basalt pour ce modèle ({}).",
                rec_kv.join(", ")
            )
        };
        s.items.push(Item {
            key: "kv",
            value: json!(kv),
            why,
        });
    }
    let is_qwen4 = id.starts_with("Qwen4-35B-A3B");
    let kv_total = kv
        .filter(|_| is_qwen4)
        .and_then(|k| QWEN4_KV_256K.iter().find(|(n, _)| *n == k))
        .map(|(_, g)| g * context as f64 / 262_144.0);

    // A long context: keep part of the KV on the card and the rest in RAM.
    let (mut kv_vram, mut kv_ram) = (kv_total.unwrap_or(2.0), 0.0);
    if context > 262_144 && KV_RESIDENT.contains(&id.as_str()) && kv != Some("k8v5") {
        let resident = 131_072u64;
        if let Some(total) = kv_total {
            kv_vram = total * resident as f64 / context as f64;
            kv_ram = total - kv_vram;
        }
        s.items.push(Item {
            key: "kv-resident",
            value: json!(resident),
            why: match kv_total {
                Some(total) => tr!("At {context} tokens the KV would weigh about {total:.1} GiB: {resident} cells stay on the card (≈{kv_vram:.1} GiB), the rest goes to locked RAM (≈{kv_ram:.1} GiB).", "À {context} tokens le KV pèserait environ {total:.1} Gio: {resident} cellules restent sur la carte (≈{kv_vram:.1} Gio), le reste va en RAM verrouillée (≈{kv_ram:.1} Gio)."),
                None => tr!("Beyond 262,144 tokens, keeping {resident} KV cells on the card and the rest in RAM leaves VRAM for the model.", "Au-delà de 262 144 tokens, garder {resident} cellules de KV sur la carte et le reste en RAM laisse de la VRAM au modèle."),
            },
        });
    }

    // What does not fit on the card.
    let reserve_gib = 0.7;
    let card_room = (vram - others - reserve_gib - 1.0).max(0.0); // 1 GiB of workspace and session, an estimate
    let spill = (pack_gib + kv_vram - card_room).max(0.0);
    if experts_in_ram {
        s.items.push(Item {
            key: "resident-experts",
            value: json!(true),
            why: if spill > 0.0 {
                tr!("{pack_gib:.1} GiB pack for ≈{card_room:.1} GiB usable on the card: ≈{spill:.1} GiB of experts outside VRAM. Keeping them in locked RAM avoids re-reading them from the SSD; Basalt sizes this share itself and falls back to a file mapping if RAM runs short.", "Pack de {pack_gib:.1} Gio pour ≈{card_room:.1} Gio utilisables sur la carte: ≈{spill:.1} Gio d'experts hors VRAM. Les garder en RAM verrouillée évite de les relire sur le SSD; Basalt dimensionne cette part seul et retombe sur un mappage de fichier si la RAM manque.")
            } else {
                tr!("The pack should fit on the card; this setting then only matters if experts spill over.", "Le pack devrait tenir sur la carte; ce réglage ne sert alors que si des experts débordent.")
            },
        });
        if spill > lockable {
            s.warnings.push(tr!("≈{spill:.1} GiB of experts outside VRAM for ≈{lockable:.1} GiB of lockable RAM (45% of {ram:.0} GiB on Windows): part will be read from the SSD, which slows generation. A more compact pack (lower quantization) would run faster on this machine.", "≈{spill:.1} Gio d'experts hors VRAM pour ≈{lockable:.1} Gio de RAM verrouillable (45 % de {ram:.0} Gio sous Windows): une partie sera lue sur le SSD, ce qui ralentit la génération. Un pack plus compact (quantification plus basse) irait plus vite sur cette machine."));
        }
    } else if spill > 0.0 {
        s.warnings.push(tr!("Dense model: by a rough estimate, its {pack_gib:.1} GiB and its KV exceed the card by ≈{spill:.1} GiB. If Basalt refuses to start, its message gives the exact figures: lower the context then.", "Modèle dense: d'après une estimation grossière, ses {pack_gib:.1} Gio et son KV dépassent la carte de ≈{spill:.1} Gio. Si Basalt refuse le démarrage, son message donne les chiffres exacts: réduisez alors le contexte."));
    }

    // The n-gram table: whole in RAM when there is room for it, else read from the SSD.
    let mut table_ram = 0.0;
    if NGRAM.contains(&id.as_str()) {
        let table = 11.0; // the IQ4_NL table of Qwen4-35B-A3B is 10.7 GiB; a rough size for the others
        let left = lockable - spill.min(lockable) - kv_ram;
        let in_ram = left >= table + 1.0;
        if in_ram {
            table_ram = table;
        }
        s.items.push(Item {
            key: "ple-io",
            value: json!(if in_ram { "ram" } else { "direct" }),
            why: if in_ram {
                tr!("≈{left:.1} GiB of lockable RAM remain after the experts: enough for the whole n-gram table (≈{table:.0} GiB), faster than reads from the SSD.", "≈{left:.1} Gio de RAM verrouillable restent après les experts: assez pour la table n-gram entière (≈{table:.0} Gio), plus rapide que des lectures sur le SSD.")
            } else {
                tr!("Only ≈{:.1} GiB of lockable RAM remain after the experts, less than the n-gram table (≈{table:.0} GiB): it is read from the SSD in 4 KiB blocks and takes no RAM.", "Il ne reste que ≈{:.1} Gio de RAM verrouillable après les experts, moins que la table n-gram (≈{table:.0} Gio): elle est lue sur le SSD par blocs de 4 Kio et ne prend pas de RAM.", left.max(0.0))
            },
        });
    }

    // The reserve of the documentation's one-card example is for the models that spill experts to RAM.
    if others > 0.3 && experts_in_ram {
        s.items.push(Item {
            key: "vram-reserve-mib",
            value: json!(700),
            why: tr!("The card also drives the desktop (≈{others:.1} GiB already taken by other programs): a 700 MiB margin, the value in the docs' \"one card\" example, keeps a display spike from failing an allocation.", "La carte affiche aussi le bureau (≈{others:.1} Gio déjà pris par d'autres programmes): 700 Mio de marge, la valeur de l'exemple « une carte » de la doc, évitent qu'un pic d'affichage fasse échouer une allocation."),
        });
    }

    let need = spill + kv_ram + table_ram;
    if need > ram - 6.0 {
        s.warnings.push(tr!("Estimated RAM need ≈{need:.1} GiB for {ram:.0} GiB installed (including ≈6 GiB for Windows and your programs): close memory-hungry applications, or lower the context.", "Besoin estimé en RAM ≈{need:.1} Gio pour {ram:.0} Gio installés (dont ≈6 Gio pour Windows et vos programmes): fermez les applications gourmandes, ou réduisez le contexte."));
    }
    s.remarks.push(tr!("pool-workers and pool-affinity are not suggested: on a hybrid processor (P and E cores), Basalt itself measures two layouts at the first decode and keeps the faster. A fixed value (like the \"8\" of a Ryzen X3D) would prevent that.", "pool-workers et pool-affinity ne sont pas proposés: sur un processeur hybride (cœurs P et E), Basalt mesure lui-même deux répartitions au premier décodage et garde la plus rapide. Une valeur fixée (comme le « 8 » d'un Ryzen X3D) l'en empêcherait."));
    s.remarks.push(tr!("expert-cache and resident-budget-gib stay automatic: Basalt takes what fits after the weights, the session and the reserve.", "expert-cache et resident-budget-gib restent automatiques: Basalt prend ce qui tient après les poids, la session et la réserve."));
    s.remarks.push(tr!("These are estimates drawn from Basalt's docs, not measurements: run \"Check\", start, then compare with the benchmark in Basalt's console.", "Ce sont des estimations tirées de la doc de Basalt, pas des mesures: lancez « Vérifier », démarrez, puis comparez avec le benchmark de la console de Basalt."));
    s
}
