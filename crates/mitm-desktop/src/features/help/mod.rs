use std::sync::LazyLock;
use eframe::egui::{self, RichText};
use crate::widgets::section::section;
use crate::widgets::toast;

const SPEC: &str = include_str!("../../../../../docs/WORKSPACE_FILE.md");
const EXAMPLE: &str = include_str!("../../../../../examples/online-store.mitm.json");

const RULES: &str = "\
You convert an API description into one mitm workspace file (JSON) that the mitm app can import.

# Rules

- Reply with a single JSON code block and nothing else.
- Follow the format below exactly. Unknown fields are errors, so use only the fields it documents.
- \"format\" is \"mitm-workspace\" and \"version\" is 1.
- Put the base URL in an environment variable and start every url with it, like {{baseUrl}}/orders. Use {{name}} for any value that changes between environments or runs.
- Group requests into collections by resource or feature. One request per endpoint.
- Query parameters go in \"params\", not in the url. Give POST, PUT and PATCH requests a realistic \"body\".
- Credentials, passwords and tokens are variables with \"secret\": true. Fill in the values the API description gives (for example staging test accounts). If it gives none, leave the value out. Never invent values.
- When a response returns something a later request needs (a token, an id), add an \"extract\" rule that saves it to a variable and use {{variable}} afterwards. When a request needs another one to run first, list it in \"before\" by \"ref\".
- Add \"examples\" with a sample response for the main success and error cases. Use only responses that are real: shown in the API description, or returned by the API itself. If you can send HTTP requests, test an endpoint to get its example, but first tell me which requests you will send and wait for my confirmation, since they hit a real API. If you cannot send requests, leave the example out rather than inventing one.
- Leave out fields that are at their default.";

static FORMAT: LazyLock<String> = LazyLock::new(|| format!("{SPEC}\n\n# Example file\n\n```json\n{EXAMPLE}\n```\n"));
static PROMPT: LazyLock<String> = LazyLock::new(|| format!("{RULES}\n\n# Format\n\n{}\n# API to convert\n\n", *FORMAT));

pub fn show(ui: &mut egui::Ui) {
    section(ui, "Import a collection");
    for step in [
        "Open the workspace menu in the top bar and choose Import…",
        "Drop a .mitm.json file or a Postman v2.1 collection on the window, or paste JSON.",
        "Pick New workspace or Into the current workspace. The preview shows what will be created.",
    ] {
        ui.label(format!("•  {step}"));
    }

    section(ui, "Generate one with AI");
    ui.label(RichText::new("Paste the prompt into an AI chat, then add your API docs, cURL commands or OpenAPI spec below it.").weak());
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui.button("Copy prompt").on_hover_text("Rules, format and example, ready for your API description").clicked() {
            copy(ui, &PROMPT, "Prompt copied");
        }
        if ui.button("Copy format only").on_hover_text("The file format and example, without the rules").clicked() {
            copy(ui, &FORMAT, "Format copied");
        }
    });
    ui.add_space(6.0);

    egui::ScrollArea::vertical().id_salt("help_prompt").auto_shrink([false, false]).show(ui, |ui| {
        ui.add(
            egui::TextEdit::multiline(&mut PROMPT.as_str())
                .font(egui::TextStyle::Monospace)
                .desired_width(f32::INFINITY),
        );
    });
}

fn copy(ui: &egui::Ui, text: &str, message: &str) {
    ui.ctx().copy_text(text.to_string());
    toast::push(ui.ctx(), Ok(message.to_string()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_carries_the_rules_the_spec_and_the_example_and_ends_open() {
        assert!(PROMPT.starts_with("You convert"));
        assert!(PROMPT.contains("# Workspace files"));
        assert!(PROMPT.contains("\"name\": \"Online Store\""));
        assert!(PROMPT.trim_end().ends_with("# API to convert"));
    }
}
