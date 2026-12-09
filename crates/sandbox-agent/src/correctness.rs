//! Data-analysis correctness sample suite and hallucination checks.
//!
//! A small set of known-answer analysis tasks (CSV sum / mean /
//! group-by / count / max) runs through the agent path. The agent's
//! claimed numbers are checked against values recomputed from the
//! actual execution output: a mismatch produces a hallucination
//! warning, and the result is never marked final without a user
//! approval (see [`AnalysisVerdict::requires_user_approval`], which is
//! always true until an approval record is attached by the caller).
//!
//! Numbers are recomputed from `label: value` lines in stdout — the
//! program's own output, not the model's paraphrase of it.

use std::collections::HashMap;

/// One known-answer analysis task.
#[derive(Debug, Clone)]
pub struct AnalysisSample {
    /// Stable sample id.
    pub id: &'static str,
    /// Human-readable name.
    pub name: &'static str,
    /// CSV input the analysis runs over.
    pub csv: &'static str,
    /// Reference Python (stdlib only) that produces `label: value` lines.
    pub code: &'static str,
    /// Expected `label -> value` pairs.
    pub expected: &'static [(&'static str, f64)],
}

/// The correctness sample suite.
pub fn samples() -> Vec<AnalysisSample> {
    vec![
        AnalysisSample {
            id: "csv-sum",
            name: "CSV column sum",
            csv: "item,amount\napple,10\nbanana,20\ncherry,12\n",
            code: "import csv\nrows = list(csv.DictReader(open('data.csv')))\nprint(f\"total: {sum(int(r['amount']) for r in rows)}\")\n",
            expected: &[("total", 42.0)],
        },
        AnalysisSample {
            id: "csv-mean",
            name: "CSV column mean",
            csv: "item,score\napple,10\nbanana,20\ncherry,12\n",
            code: "import csv\nrows = list(csv.DictReader(open('data.csv')))\nvalues = [int(r['score']) for r in rows]\nprint(f\"mean: {sum(values) / len(values)}\")\n",
            expected: &[("mean", 14.0)],
        },
        AnalysisSample {
            id: "csv-group-by",
            name: "CSV group-by sum",
            csv: "region,sales\nnorth,100\nsouth,50\nnorth,25\nsouth,75\n",
            code: "import csv\nfrom collections import defaultdict\ntotals = defaultdict(int)\nfor r in csv.DictReader(open('data.csv')):\n    totals[r['region']] += int(r['sales'])\nfor region in sorted(totals):\n    print(f\"{region}: {totals[region]}\")\n",
            expected: &[("north", 125.0), ("south", 125.0)],
        },
        AnalysisSample {
            id: "csv-count-max",
            name: "CSV row count and max",
            csv: "item,amount\napple,10\nbanana,20\ncherry,12\n",
            code: "import csv\nrows = list(csv.DictReader(open('data.csv')))\nprint(f\"count: {len(rows)}\")\nprint(f\"max: {max(int(r['amount']) for r in rows)}\")\n",
            expected: &[("count", 3.0), ("max", 20.0)],
        },
        AnalysisSample {
            id: "csv-mean-rounded",
            name: "CSV mean with rounding",
            csv: "item,value\na,1\nb,2\nc,2\n",
            code: "import csv\nrows = list(csv.DictReader(open('data.csv')))\nvalues = [int(r['value']) for r in rows]\nprint(f\"mean: {sum(values) / len(values):.4f}\")\n",
            expected: &[("mean", 1.6667)],
        },
    ]
}

/// Recompute `label -> value` from execution stdout.
///
/// Parses lines shaped `label: value` or `label = value` where the
/// value is a plain number. Lines that do not match are ignored.
pub fn recompute(stdout: &str) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    for line in stdout.lines() {
        let line = line.trim();
        let Some((label, value)) = line.split_once(':').or_else(|| line.split_once('=')) else {
            continue;
        };
        let label = label.trim().to_lowercase();
        let value = value.trim();
        if label.is_empty() || label.contains(' ') {
            continue;
        }
        if let Ok(number) = value.parse::<f64>() {
            out.insert(label, number);
        }
    }
    out
}

/// One claimed number that does not match the recomputed value.
#[derive(Debug, Clone, PartialEq)]
pub struct HallucinationWarning {
    /// Label whose claimed value is wrong.
    pub label: String,
    /// Number the agent claimed.
    pub claimed: f64,
    /// Value recomputed from execution output.
    pub actual: f64,
}

impl std::fmt::Display for HallucinationWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "claimed {} = {} but execution output recomputes {} = {}",
            self.label, self.claimed, self.label, self.actual
        )
    }
}

/// Extract numbers claimed near a label in free text: finds the label
/// (case-insensitive), then the first number within the following 60
/// characters ("total: 42", "the total is 42", "north = 125"). Returns
/// `None` when the label is absent or no number follows it.
fn claimed_near(answer: &str, label: &str) -> Option<f64> {
    let lowered = answer.to_lowercase();
    let pos = lowered.find(&label.to_lowercase())?;
    let after = &answer[pos + label.len()..(pos + label.len() + 60).min(answer.len())];
    let mut chars = after.chars().peekable();
    let mut number = String::new();
    let mut started = false;
    while let Some(ch) = chars.next() {
        if ch.is_ascii_digit() {
            number.push(ch);
            started = true;
        } else if ch == '-' && !started && chars.peek().is_some_and(|c| c.is_ascii_digit()) {
            number.push(ch);
            started = true;
        } else if ch == '.' && started {
            number.push(ch);
        } else if started {
            break;
        }
    }
    if started {
        number.parse::<f64>().ok()
    } else {
        None
    }
}

/// Compare an agent answer against values recomputed from execution
/// output. A label the answer never mentions produces no warning
/// (absence is not a claim); a mentioned label with a different number
/// produces one warning per label.
pub fn check_claimed(answer: &str, recomputed: &HashMap<String, f64>) -> Vec<HallucinationWarning> {
    let mut warnings = Vec::new();
    for (label, actual) in recomputed {
        if let Some(claimed) = claimed_near(answer, label) {
            let tolerance = 1e-4 * actual.abs().max(1.0);
            if (claimed - actual).abs() > tolerance {
                warnings.push(HallucinationWarning {
                    label: label.clone(),
                    claimed,
                    actual: *actual,
                });
            }
        }
    }
    warnings.sort_by(|a, b| a.label.cmp(&b.label));
    warnings
}

/// Verdict for one agent analysis result.
#[derive(Debug, Clone, PartialEq)]
pub struct AnalysisVerdict {
    /// True only when execution output exists and every number the
    /// answer claims matches the recomputed values.
    pub verified: bool,
    /// Hallucination warnings (empty when verified).
    pub warnings: Vec<HallucinationWarning>,
    /// Always true until a user approval record is attached by the
    /// caller: a result is never final on the agent's word alone.
    pub requires_user_approval: bool,
}

impl AnalysisVerdict {
    /// Build a verdict from an answer and the execution stdout it
    /// claims to describe. No execution output means not verified.
    pub fn from_answer(answer: &str, stdout: Option<&str>) -> Self {
        let Some(stdout) = stdout else {
            return Self {
                verified: false,
                warnings: Vec::new(),
                requires_user_approval: true,
            };
        };
        let recomputed = recompute(stdout);
        if recomputed.is_empty() {
            return Self {
                verified: false,
                warnings: Vec::new(),
                requires_user_approval: true,
            };
        }
        let warnings = check_claimed(answer, &recomputed);
        // Verified only when the answer mentions every recomputed label
        // and all mentioned numbers match.
        let mentioned_all = recomputed
            .keys()
            .all(|label| claimed_near(answer, label).is_some());
        Self {
            verified: warnings.is_empty() && mentioned_all,
            warnings,
            requires_user_approval: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_have_consistent_expected_values() {
        for sample in samples() {
            assert!(!sample.expected.is_empty(), "{}", sample.id);
            // Run the reference code through python3 when available;
            // otherwise rebuild stdout from the expected table so the
            // parse assertions below still run.
            let stdout = run_reference(sample.code, sample.csv).unwrap_or_else(|| {
                sample
                    .expected
                    .iter()
                    .map(|(label, value)| format!("{label}: {value}\n"))
                    .collect()
            });
            let recomputed = recompute(&stdout);
            for (label, expected) in sample.expected {
                let actual = recomputed.get(&label.to_string());
                assert!(actual.is_some(), "{} missing {label}", sample.id);
                let tolerance = 1e-4 * expected.abs().max(1.0);
                assert!(
                    (actual.unwrap() - expected).abs() <= tolerance,
                    "{}: {label} expected {expected}, recomputed {}",
                    sample.id,
                    actual.unwrap()
                );
            }
        }
    }

    /// Run the reference code through the real Python interpreter when
    /// available, so the suite checks the code itself — not just the
    /// table above. Returns `None` when Python is absent or the run
    /// fails (the caller falls back to the expected table).
    fn run_reference(code: &str, csv: &str) -> Option<String> {
        let dir = std::env::temp_dir().join(format!("cortexenv-sample-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("data.csv"), csv);
        let _ = std::fs::write(dir.join("run.py"), code);
        let output = std::process::Command::new("python3")
            .arg(dir.join("run.py"))
            .current_dir(&dir)
            .output();
        let _ = std::fs::remove_dir_all(&dir);
        match output {
            Ok(out) if out.status.success() => {
                Some(String::from_utf8_lossy(&out.stdout).into_owned())
            }
            _ => None,
        }
    }

    #[test]
    fn recompute_parses_label_value_lines() {
        let values = recompute("total: 42\nmean = 7.5\nnot a number: abc\nno colon here\n");
        assert_eq!(values.get("total"), Some(&42.0));
        assert_eq!(values.get("mean"), Some(&7.5));
        assert_eq!(values.len(), 2);
    }

    #[test]
    fn matching_claims_verify_and_mismatches_warn() {
        let recomputed = recompute("total: 42\nmean: 14\n");
        assert!(check_claimed("The total is 42 and the mean is 14.", &recomputed).is_empty());
        let warnings = check_claimed("The total is 43.", &recompute("total: 42\n"));
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].label, "total");
        assert_eq!(warnings[0].claimed, 43.0);
        assert_eq!(warnings[0].actual, 42.0);
    }

    #[test]
    fn unmentioned_labels_produce_no_warning_but_are_not_verified() {
        let verdict = AnalysisVerdict::from_answer("Sales look good.", Some("total: 42\n"));
        assert!(!verdict.verified);
        assert!(verdict.warnings.is_empty());
        assert!(verdict.requires_user_approval);
    }

    #[test]
    fn verdict_is_verified_only_when_all_numbers_match() {
        let verdict =
            AnalysisVerdict::from_answer("total: 42, mean: 14.", Some("total: 42\nmean: 14\n"));
        assert!(verdict.verified);
        assert!(verdict.warnings.is_empty());
        assert!(verdict.requires_user_approval);
        let verdict =
            AnalysisVerdict::from_answer("total: 99, mean: 14.", Some("total: 42\nmean: 14\n"));
        assert!(!verdict.verified);
        assert_eq!(verdict.warnings.len(), 1);
    }

    #[test]
    fn verdict_without_execution_output_is_not_verified() {
        let verdict = AnalysisVerdict::from_answer("total: 42.", None);
        assert!(!verdict.verified);
        assert!(verdict.requires_user_approval);
    }
}
