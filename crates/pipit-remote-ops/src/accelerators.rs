use tokio_util::sync::CancellationToken;

use crate::{OpsError, RemoteOps};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcceleratorKind {
    Nvidia,
    Ascend,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Accelerator {
    pub kind: AcceleratorKind,
    pub id: String,
    pub model: String,
    pub memory_used_mib: Option<u64>,
    pub memory_total_mib: Option<u64>,
    pub utilization: Option<f32>,
    pub temperature: Option<f32>,
    pub watts: Option<f32>,
}

#[derive(Clone, Default)]
pub(crate) struct AcceleratorCache {
    absent: [bool; 2],
    latest: [Vec<Accelerator>; 2],
}

impl AcceleratorCache {
    pub fn devices(&self) -> Vec<Accelerator> {
        self.latest.iter().flatten().cloned().collect()
    }

    pub fn absent(&self) -> bool {
        self.absent.iter().all(|absent| *absent)
    }

    pub async fn refresh(&mut self, remote: &RemoteOps, stop: &CancellationToken) {
        const COMMANDS: [&str; 2] = [
            "LC_ALL=C nvidia-smi --query-gpu=index,name,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw --format=csv,noheader,nounits",
            "LC_ALL=C npu-smi info",
        ];
        for (index, command) in COMMANDS.iter().enumerate() {
            if self.absent[index] || stop.is_cancelled() {
                continue;
            }
            let Ok(result) = remote.capture(command, stop).await else {
                continue;
            };
            if result.code == Some(0) {
                self.latest[index] = if index == 0 {
                    parse_nvidia(&result.output)
                } else {
                    parse_ascend(&result.output)
                };
                if self.latest[index].is_empty() && result.output.trim().is_empty() {
                    self.absent[index] = true;
                }
            } else if matches!(result.error(), OpsError::Unsupported)
                || result.output.to_ascii_lowercase().contains("no device")
                || result.stderr.to_ascii_lowercase().contains("no device")
            {
                self.absent[index] = true;
                self.latest[index].clear();
            }
        }
    }
}

fn number<T: std::str::FromStr>(text: &str) -> Option<T> {
    text.trim().parse().ok()
}

fn float(text: &str) -> Option<f32> {
    number::<f32>(text).filter(|value| value.is_finite() && *value >= 0.)
}

fn csv(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut input = line.chars().peekable();
    while let Some(ch) = input.next() {
        match ch {
            '"' if quoted && input.peek() == Some(&'"') => {
                input.next();
                cell.push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => cells.push(std::mem::take(&mut cell).trim().into()),
            _ => cell.push(ch),
        }
    }
    if quoted {
        return Vec::new();
    }
    cells.push(cell.trim().into());
    cells
}

fn parse_nvidia(output: &str) -> Vec<Accelerator> {
    output
        .lines()
        .filter_map(|line| {
            let parts = csv(line);
            let [id, model, used, total, util, temp, watts] = parts.as_slice() else {
                return None;
            };
            number::<u32>(id)?;
            Some(Accelerator {
                kind: AcceleratorKind::Nvidia,
                id: id.clone(),
                model: model.clone(),
                memory_used_mib: number(used),
                memory_total_mib: number(total),
                utilization: float(util),
                temperature: float(temp),
                watts: float(watts),
            })
        })
        .collect()
}

fn split_usage(value: &str) -> Option<(u64, u64)> {
    let (used, total) = value.split_once('/')?;
    Some((
        used.split_whitespace().next_back()?.parse().ok()?,
        total.split_whitespace().next()?.parse().ok()?,
    ))
}

fn parse_ascend(output: &str) -> Vec<Accelerator> {
    let mut devices = Vec::new();
    let mut parent = None::<(String, String, Option<f32>, Option<f32>)>;
    for line in output.lines() {
        let mut row = line.trim().trim_matches('|').split('|').map(str::trim);
        let Some(head) = row.next() else { continue };
        let Some(health_or_bus) = row.next() else {
            continue;
        };
        let Some(metrics) = row.next() else { continue };
        let mut names = head.split_whitespace();
        let Some(id) = names.next().filter(|value| number::<u32>(value).is_some()) else {
            continue;
        };
        let Some(model_or_chip) = names.next() else {
            continue;
        };
        if health_or_bus.contains(':') && health_or_bus.contains('.') {
            let Some((npu, model, watts, temperature)) = parent.as_ref() else {
                continue;
            };
            let stats = metrics.split_whitespace().collect::<Vec<_>>();
            let usage = metrics.rsplit_once('/').and_then(|(used_values, total)| {
                split_usage(&format!(
                    "{} / {total}",
                    used_values.split_whitespace().next_back()?
                ))
            });
            devices.push(Accelerator {
                kind: AcceleratorKind::Ascend,
                id: format!("{npu}/{id}"),
                model: model.clone(),
                memory_used_mib: usage.map(|p| p.0),
                memory_total_mib: usage.map(|p| p.1),
                utilization: stats.first().and_then(|part| float(part)),
                temperature: *temperature,
                watts: *watts,
            });
        } else if !health_or_bus.is_empty() {
            let mut readings = metrics.split_whitespace();
            let power = readings.next().and_then(float);
            let temp = readings.next().and_then(float);
            parent = Some((id.to_owned(), model_or_chip.to_owned(), power, temp));
        }
    }
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiple_nvidia_cards_allow_unknown_fields_and_ignore_diagnostics() {
        let cards = parse_nvidia(
            "0, NVIDIA A100, 100, 81920, 14, 44, 90.25\n1, \"NVIDIA, B\", N/A, 48000, 29, N/A, [Not Supported]\ncommand warning",
        );
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].watts, Some(90.25));
        assert_eq!(cards[1].model, "NVIDIA, B");
        assert_eq!(cards[1].memory_used_mib, None);
    }

    #[test]
    fn ascend_chips_pair_with_device_health_and_hbm_rows() {
        let device = "| NPU Name | Health | Power(W) Temp(C) Hugepages-Usage(page) |\n\
            | Chip Device | Bus-Id | Aicore(%) Memory-Usage(MB) HBM-Usage(MB) |\n\
            | 0 910B | OK | 90.1 43 0 / 0 |\n\
            | 0 0 | 0000:5e:00.0 | 13 110 / 4096 707 / 32768 |\n\
            | 1 310P3 | OK | N/A 45 0 / 0 |\n\
            | 0 1 | 0000:6d:00.0 | 30 220 / 16384 |";
        let cards = parse_ascend(device);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].memory_used_mib, Some(707));
        assert_eq!(cards[1].id, "1/0");
        assert_eq!(cards[1].watts, None);
        assert!(parse_ascend("NPU driver unavailable").is_empty());
    }
}
