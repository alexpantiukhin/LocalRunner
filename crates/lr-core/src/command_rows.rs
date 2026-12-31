use crate::model::Zone;
use crate::profile::{
    effective_zones, listed_platforms, resolve_for_platform, PlatformOverride, Profile, StepSpec,
    VariantWhen,
};
use serde::Serialize;

/// The commands of one block of a profile with the runners that really take them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandRow {
    /// The block: `common`, `zone lan`, `variant win` or `platform ios`.
    pub variant: String,
    /// The zones it serves, nearest first; empty when other blocks take all of its runners.
    pub zones: Vec<Zone>,
    /// The platforms it serves; empty for any.
    pub platforms: Vec<String>,
    /// The platforms whose runners a variant tried before this block takes.
    pub platforms_except: Vec<String>,
    /// The other conditions, one line each: `tags`, `programs` and `runner` of the filter, the
    /// programs required instead of those of the profile, the variants tried first.
    pub conditions: Vec<String>,
    /// The steps with the command templates as the file has them.
    pub steps: Vec<StepSpec>,
}

#[derive(Clone, PartialEq, Eq)]
struct Platforms {
    only: Option<Vec<String>>,
    except: Vec<String>,
}

impl Platforms {
    fn of(only: Option<Vec<String>>) -> Platforms {
        Platforms {
            only,
            except: Vec::new(),
        }
    }

    fn meets(&self, taken: &[String]) -> bool {
        taken.is_empty()
            || self
                .only
                .as_ref()
                .is_none_or(|only| only.iter().any(|platform| taken.contains(platform)))
    }

    /// What is left without the `taken` platforms, all of them when it names none.
    fn without(mut self, taken: &[String]) -> Option<Platforms> {
        if taken.is_empty() {
            return None;
        }
        match &mut self.only {
            Some(only) => {
                only.retain(|platform| !taken.contains(platform));
                if only.is_empty() {
                    return None;
                }
            }
            None => {
                let new = taken
                    .iter()
                    .filter(|platform| !self.except.contains(platform));
                let new: Vec<String> = new.cloned().collect();
                self.except.extend(new);
            }
        }
        Some(self)
    }
}

fn alternatives(key: &str, values: &[String]) -> Option<String> {
    (!values.is_empty()).then(|| format!("{key} {}", values.join(" or ")))
}

struct Block<'a> {
    variant: String,
    zones: Vec<Zone>,
    platforms: Option<Vec<String>>,
    when: &'a VariantWhen,
    programs: Option<Vec<String>>,
    /// How many variants are tried before the block.
    after: usize,
    steps: Vec<StepSpec>,
}

impl Block<'_> {
    /// Whether every runner of a zone and a platform that this block may take is taken by a
    /// variant with the filter `earlier`.
    fn is_hidden_by(&self, earlier: &VariantWhen) -> bool {
        let rest = |when: &VariantWhen| VariantWhen {
            zones: Vec::new(),
            platforms: Vec::new(),
            ..when.clone()
        };
        rest(self.when).is_within(&rest(earlier))
    }

    fn may_share_a_runner_with(&self, earlier: &VariantWhen) -> bool {
        let (mine, theirs) = (&self.when.runners, &earlier.runners);
        mine.is_empty() || theirs.is_empty() || mine.iter().any(|r| theirs.contains(r))
    }

    fn rows(self, p: &Profile) -> Vec<CommandRow> {
        let mut served: Vec<(Zone, Platforms)> = self
            .zones
            .iter()
            .map(|zone| (*zone, Platforms::of(self.platforms.clone())))
            .collect();
        let mut first: Vec<&str> = Vec::new();
        for earlier in &p.variants[..self.after] {
            let when = &earlier.when;
            let takes = |zone: &Zone, platforms: &Platforms| {
                (when.zones.is_empty() || when.zones.contains(zone))
                    && platforms.meets(&when.platforms)
            };
            if self.is_hidden_by(when) {
                served = served
                    .into_iter()
                    .filter_map(|(zone, platforms)| match takes(&zone, &platforms) {
                        true => Some((zone, platforms.without(&when.platforms)?)),
                        false => Some((zone, platforms)),
                    })
                    .collect();
            } else if self.may_share_a_runner_with(when)
                && served
                    .iter()
                    .any(|(zone, platforms)| takes(zone, platforms))
            {
                first.push(&earlier.name);
            }
        }
        let mut conditions: Vec<String> = [
            alternatives("tags", &self.when.tags),
            alternatives("programs", &self.when.programs),
            alternatives("runner", &self.when.runners),
        ]
        .into_iter()
        .flatten()
        .collect();
        conditions.extend(self.programs.as_ref().map(|own| match own.is_empty() {
            true => "needs no programs, whatever the profile lists".to_string(),
            false => format!(
                "needs {} instead of the programs of the profile",
                own.join(", ")
            ),
        }));
        if !served.is_empty() {
            conditions.extend(
                first
                    .iter()
                    .map(|name| format!("not taken by variant {name}")),
            );
        }
        let mut areas: Vec<(Vec<Zone>, Platforms)> = Vec::new();
        for (zone, platforms) in served {
            match areas.iter_mut().find(|(_, known)| *known == platforms) {
                Some((zones, _)) => zones.push(zone),
                None => areas.push((vec![zone], platforms)),
            }
        }
        if areas.is_empty() {
            areas.push((Vec::new(), Platforms::of(self.platforms)));
        }
        areas
            .into_iter()
            .map(|(zones, platforms)| CommandRow {
                variant: self.variant.clone(),
                zones,
                platforms: platforms.only.unwrap_or_default(),
                platforms_except: platforms.except,
                conditions: conditions.clone(),
                steps: self.steps.clone(),
            })
            .collect()
    }
}

/// The commands of `p` as rows: the common block, the zone blocks, the variants in the order they
/// are tried, the platform overrides. A row names the zones and platforms left to the block after
/// the blocks that replace it; a block whose zones are left with different platforms gives a row
/// for each, and one that is left with no runner a row without zones.
pub fn command_rows(p: &Profile) -> Vec<CommandRow> {
    let any = VariantWhen::default();
    let zones = effective_zones(p);
    let listed = Some(listed_platforms(p)).filter(|l| !l.is_empty());
    let unserved = |zone: &Zone| {
        p.common && matches!(zone, Zone::Local | Zone::Shared) && !p.zone_steps.contains_key(zone)
    };
    let common: Vec<Zone> = zones.iter().copied().filter(unserved).collect();
    let block = |variant: String,
                 zones: Vec<Zone>,
                 platforms: Option<Vec<String>>,
                 steps: &[StepSpec]| Block {
        variant,
        zones,
        platforms,
        when: &any,
        programs: None,
        after: p.variants.len(),
        steps: steps.to_vec(),
    };
    let replaces = |over: &PlatformOverride| over.command.is_some() || over.steps.is_some();
    let mut blocks = Vec::new();
    if p.common {
        let plain = listed.clone().map(|list| {
            let own = |platform: &String| !p.platform_overrides.get(platform).is_some_and(replaces);
            list.into_iter().filter(own).collect::<Vec<_>>()
        });
        let left = match plain.as_ref().is_some_and(Vec::is_empty) {
            true => Vec::new(),
            false => common.clone(),
        };
        blocks.push(block("common".into(), left, plain, &p.steps));
    }
    for (zone, own) in &p.zone_steps {
        let served = zones.contains(zone).then_some(*zone).into_iter().collect();
        let name = format!("zone {}", zone.as_str());
        blocks.push(block(name, served, listed.clone(), &own.steps));
    }
    for (after, v) in p.variants.iter().enumerate() {
        let mut platforms = match v.when.platforms.is_empty() {
            true => listed.clone(),
            false => Some(v.when.platforms.clone()),
        };
        let mut unlisted = false;
        if let (Some(platforms), Some(listed)) = (&mut platforms, &listed) {
            unlisted = !platforms.iter().any(|x| listed.contains(x));
            if !unlisted {
                platforms.retain(|x| listed.contains(x));
            }
        }
        let wanted =
            |zone: &Zone| !unlisted && (v.when.zones.is_empty() || v.when.zones.contains(zone));
        blocks.push(Block {
            variant: format!("variant {}", v.name),
            zones: zones.iter().copied().filter(wanted).collect(),
            platforms,
            when: &v.when,
            programs: v
                .programs
                .as_ref()
                .map(|own| own.iter().map(|x| x.name.clone()).collect()),
            after,
            steps: v.steps.clone(),
        });
    }
    for (platform, over) in &p.platform_overrides {
        if !replaces(over) {
            continue;
        }
        let steps = resolve_for_platform(p, platform).map_or_else(|_| p.steps.clone(), |r| r.steps);
        let platforms = Some(vec![platform.clone()]);
        blocks.push(block(
            format!("platform {platform}"),
            common.clone(),
            platforms,
            &steps,
        ));
    }
    blocks.into_iter().flat_map(|b| b.rows(p)).collect()
}
