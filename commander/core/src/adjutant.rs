//! The adjutant — the commander's chat partner.
//!
//! One codex thread the daemon keeps for the commander (not tied to a base).
//! Every message carries a fresh briefing of the space, so the adjutant can
//! answer "what is cx-2 doing?" or "what's left on zeus?" from the current
//! state; it runs read-only in the daemon's working directory and resumes the
//! same thread from message to message. The engine drives it through the
//! worker host under the reserved key (`PROJ`, `AGENT`).
//!
//! It acts through `ACTION: /endpoint?query` lines in its answer: the engine
//! strips them from the transcript, checks each against `allowed` and runs it
//! as an ordinary daemon command, logging the outcome as a SYSTEM chat line.
//! Nothing destructive is on the list (destroy, demolish, fire, shutdown, wasm
//! modules, sandbox changes stay with the commander).

use crate::model::*;

/// worker-host key: a base can't be called this (names come from the commander,
/// and this one carries a glyph no one types)
pub const PROJ: &str = "⌂hq";
pub const AGENT: &str = "adjutant";

/// briefing items kept short so a long space doesn't drown the question
const EVENTS: usize = 15;
const NOTES_CHARS: usize = 240;

/// the prompt for one message. `fresh` = no thread yet: include the standing
/// orders; a resumed thread already has them.
pub fn prompt(world: &World, clock: &str, text: &str, fresh: bool) -> String {
    let mut s = String::new();
    if fresh {
        s.push_str(
            "You are the adjutant of the Commander HQ — an RTS-style command center where the \
             commander runs software work. Bases are projects (each with a goal and usually a git \
             repository), pylons are goals/tasks of a base (todo, doing, done, blocked), sensor \
             arrays are open research questions, and units (cx-1, cx-2, ...) are codex agents \
             dispatched to pylons or sensor arrays. The commander talks to you in a chat panel and \
             may hear your answers read aloud by text-to-speech.\n\
             \n\
             How to answer:\n\
             - Be brief and direct, like a radio report: lead with the answer, a few short \
             sentences or a short list. No preamble, no markdown tables, no headings.\n\
             - Use the situation report attached to each message; it is the live state. You may \
             read files (read-only) to answer questions about a base's repository — its path is \
             in the report.\n\
             - When the commander asks you to do something, do it with ACTION lines (below) \
             instead of telling them which command to run. Say in one short sentence what you did.\n\n",
        );
    }
    s.push_str(ACTIONS);
    s.push_str(&format!("\nSITUATION REPORT ({})\n", clock));
    s.push_str(&briefing(world));
    s.push_str("\nCOMMANDER: ");
    s.push_str(text.trim());
    s.push('\n');
    s
}

/// the command set the adjutant may use, sent with every message (a thread
/// started before actions existed learns them this way too)
const ACTIONS: &str = "\
ACTIONS: to change the world, put each command on its own line in your answer, exactly as\n\
  ACTION: /endpoint?key=value&key=value\n\
URL-encode values (space = %20, & = %26). They run in order when your answer completes; the\n\
commander sees each result. Indices (i, pylon, question, cap, d, o) are the ones in the report.\n\
  /base?i=I&cwd=/abs/path[&model=M][&effort=low|medium|high]   set a base's repo / codex options\n\
  /pylon?i=I&title=T[&state=todo|doing|done|blocked][&notes=N]  create or update a pylon (goal)\n\
  /question?i=I&text=Q[&notes=N]                                 open a sensor array (question)\n\
  /struct?i=I&pylon=P|question=Q[&state=S][&resolved=1][&notes=N] edit a pylon / sensor array\n\
  /dispatch?i=I&pylon=P|question=Q[&prompt=extra orders]         send a unit to work / scout it\n\
  /continue?i=I&pylon=P|question=Q[&s=note]                      re-dispatch from the last report\n\
  /tell?i=I&agent=cx-N&s=order                                   follow-up order to a unit\n\
  /halt?i=I&agent=cx-N                                           stop a unit's running turn\n\
  /capture?s=text                                                drop a capture note\n\
  /file_capture?cap=C&proj=I                                     file a capture into a base\n\
  /decide?d=D&o=O                                                commit option O of decision D\n\
Only act when the commander asked for it or clearly agreed; never invent paths.\n\
Always also write one short plain sentence saying what you did: ACTION lines are not shown\n\
as text, and that sentence is what the commander hears.\n";

/// paths the adjutant may call, and the query keys each must not carry
const ALLOWED: &[(&str, &[&str])] = &[
    ("/base", &["sandbox"]),
    ("/pylon", &[]),
    ("/question", &[]),
    ("/struct", &[]),
    ("/dispatch", &[]),
    ("/continue", &[]),
    ("/tell", &[]),
    ("/halt", &[]),
    ("/capture", &[]),
    ("/file_capture", &[]),
    ("/decide", &[]),
];

/// may the adjutant run this command? (path, raw query)
pub fn allowed(path: &str, query: &str) -> Result<(), String> {
    let Some((_, banned)) = ALLOWED.iter().find(|(p, _)| *p == path) else {
        return Err(format!("{} is not an adjutant action", path));
    };
    for (k, _) in crate::proto::params(query) {
        if banned.contains(&k.as_str()) {
            return Err(format!("{} may not set {}", path, k));
        }
    }
    Ok(())
}

/// split an answer into the text the commander reads and its ACTION commands
pub fn actions(text: &str) -> (String, Vec<String>) {
    let mut keep = vec![];
    let mut acts = vec![];
    for line in text.lines() {
        // tolerate list markers and code ticks around the line
        let l = line.trim().trim_start_matches(|c: char| c == '-' || c == '*' || c == '`' || c.is_whitespace());
        match l.strip_prefix("ACTION:") {
            Some(rest) => {
                let cmd = rest.trim().trim_matches('`').trim();
                if !cmd.is_empty() {
                    acts.push(cmd.to_string());
                }
            }
            None => keep.push(line),
        }
    }
    (keep.join("\n").trim().to_string(), acts)
}

/// the space as a compact text report
pub fn briefing(world: &World) -> String {
    let mut s = String::new();
    if world.projects.is_empty() {
        s.push_str("No bases established.\n");
    }
    for (i, p) in world.projects.iter().enumerate() {
        s.push_str(&format!("Base i={} \"{}\"", i, p.name));
        if !p.goal.trim().is_empty() {
            s.push_str(&format!(" — goal: {}", p.goal.trim()));
        }
        if !p.status.trim().is_empty() {
            s.push_str(&format!(" — status: {}", p.status.trim()));
        }
        s.push('\n');
        match &p.cwd {
            Some(cwd) => s.push_str(&format!("  repo: {}\n", cwd)),
            None => s.push_str("  repo: none set (units can't be dispatched)\n"),
        }
        for (ti, t) in p.tasks.iter().enumerate() {
            s.push_str(&format!("  pylon={} [{}] {}", ti, t.state.label(), t.title));
            if t.unread {
                s.push_str(" (new report, unread)");
            }
            s.push('\n');
            push_notes(&mut s, &t.notes);
        }
        for (qi, q) in p.questions.iter().enumerate() {
            s.push_str(&format!("  question={} [{}] {}\n", qi, if q.resolved { "resolved" } else { "scanning" }, q.text));
            push_notes(&mut s, &q.notes);
        }
        for a in &p.agents {
            s.push_str(&format!("  unit {} {}", a.id, a.state.label()));
            if !a.task.is_empty() {
                s.push_str(&format!(" on {} \"{}\"", if a.sensor { "sensor" } else { "pylon" }, a.task));
            }
            if let Some(b) = &a.blocked_on {
                s.push_str(&format!(" — blocked on: {}", one_line(b, 160)));
            }
            if !a.last_msg.trim().is_empty() {
                s.push_str(&format!(" — last report: {}", one_line(&a.last_msg, 300)));
            }
            s.push('\n');
        }
    }
    let open: Vec<(usize, &Decision)> = world.decisions.iter().enumerate().filter(|(_, d)| !d.resolved).collect();
    if !open.is_empty() {
        s.push_str("Pending decisions:\n");
        for (di, d) in open {
            let opts: Vec<String> = d.options.iter().enumerate().map(|(o, t)| format!("o={} {}", o, t)).collect();
            s.push_str(&format!("  d={} {} (options: {})\n", di, d.title, opts.join(" / ")));
        }
    }
    if !world.captures.is_empty() {
        s.push_str("Unsorted captures:\n");
        for (ci, c) in world.captures.iter().enumerate() {
            s.push_str(&format!("  cap={} {}\n", ci, one_line(&c.text, 160)));
        }
    }
    let n = world.events.len();
    if n > 0 {
        s.push_str("Recent events (oldest first):\n");
        for e in &world.events[n.saturating_sub(EVENTS)..] {
            let base = e.proj.and_then(|i| world.projects.get(i)).map(|p| p.name.as_str()).unwrap_or("-");
            s.push_str(&format!("  {} {} {}: {}\n", e.ts, base, e.agent.as_deref().unwrap_or(""), one_line(&e.text, 200)));
        }
    }
    s
}

fn push_notes(s: &mut String, notes: &str) {
    if !notes.trim().is_empty() {
        s.push_str(&format!("    brief: {}\n", one_line(notes, NOTES_CHARS)));
    }
}

/// newlines folded, cut at `max` chars
fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        format!("{}…", flat.chars().take(max).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_prompt_has_orders_and_question() {
        let w = initial_world();
        let p = prompt(&w, "12:00", "what's up?", true);
        assert!(p.contains("You are the adjutant"));
        assert!(p.contains("No bases established."));
        assert!(p.trim_end().ends_with("COMMANDER: what's up?"));
        assert!(!prompt(&w, "12:00", "again", false).contains("You are the adjutant"));
        assert!(prompt(&w, "12:00", "again", false).contains("ACTION: /endpoint"));
    }

    #[test]
    fn splits_actions_from_text() {
        let (t, a) = actions("Setting it now.\nACTION: /base?i=1&cwd=/x/y\n- `ACTION: /dispatch?i=1&pylon=0`\nDone.");
        assert_eq!(t, "Setting it now.\nDone.");
        assert_eq!(a, vec!["/base?i=1&cwd=/x/y", "/dispatch?i=1&pylon=0"]);
    }

    #[test]
    fn allowlist() {
        assert!(allowed("/base", "i=1&cwd=/x").is_ok());
        assert!(allowed("/base", "i=1&sandbox=danger").is_err());
        assert!(allowed("/destroy", "i=0").is_err());
        assert!(allowed("/shutdown", "").is_err());
        assert!(allowed("/chat", "s=loop").is_err());
    }
}
