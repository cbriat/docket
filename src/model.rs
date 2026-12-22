use chrono::NaiveDate;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

#[derive(Clone, Debug, Serialize)]
pub struct Journal {
    pub code: String,
    pub name: String,
    pub description: String,
    pub url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RoleKind {
    /// Associate Editor and similar: workspace.pl.
    Editor,
    /// Reviewer's workspace: reviewerspace.pl.
    Reviewer,
}

#[derive(Clone, Debug, Serialize)]
pub struct Role {
    pub label: String,
    pub command: String,
    pub kind: RoleKind,
}

impl Paper {
    /// Current version, from the number "26-1234.1".
    pub fn version(&self) -> &str {
        self.number.rsplit_once('.').map(|(_, v)| v).unwrap_or("")
    }
}

/// Choices on the page that sends review requests.
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize, PartialEq)]
pub struct InviteOptions {
    /// None keeps the site's deadline (35 days for TAC).
    #[serde(default)]
    pub deadline: Option<NaiveDate>,
    /// Attach the manuscript files to the request e-mail.
    #[serde(default)]
    pub attach: bool,
    /// Send me a copy of each message.
    #[serde(default)]
    pub copy: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct InviteResult {
    pub pin: String,
    pub name: String,
    pub ok: bool,
    pub message: String,
}

/// A name from your Reviewers list on the Request a Review page.
#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct Candidate {
    pub pin: String,
    pub name: String,
    /// As the site shows it ("Prof.", "Dr.", "Mr.", …); empty when not given.
    pub title: String,
    pub affiliation: String,
    pub email: String,
    pub keywords: String,
    /// The paper's keywords found in the reviewer's keywords.
    pub matches: Vec<String>,
    /// False when already approached, author of the paper, or PIN de-activated.
    pub available: bool,
    /// On your Reviewers list (false: found in the PIN database only).
    pub in_list: bool,
    /// Recommendation score 0–100 (see recommend.rs).
    pub score: u32,
    pub reasons: Vec<String>,
    /// Possible conflict of interest.
    pub conflict: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
pub struct Author {
    pub name: String,
    pub affiliation: String,
    pub pin: String,
}

/// What the Request a Review page says about the paper.
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
pub struct PaperInfo {
    pub title: String,
    pub keywords: Vec<String>,
    pub authors: Vec<Author>,
    /// Empty until the submission details page has been captured.
    pub abstract_text: String,
    /// Reviewers of earlier versions and of a previous submission.
    pub past: Vec<PastReviewer>,
}

/// A reviewer of an earlier version or of a previous submission, as
/// "Current and Past Reviewers" on Request a Review lists them.
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
pub struct PastReviewer {
    pub pin: String,
    pub name: String,
    /// The previous submission's number; empty for the paper's own versions.
    pub from_submission: String,
    pub version: String,
    pub review_id: String,
    pub status_raw: String,
    pub state: String,
    pub recommendation: String,
    /// The page offers a box to put them in the Request List (no box: not available).
    pub available: bool,
}

/// Dates of a review shown on its Review Details page.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ReviewDates {
    pub requested: Option<NaiveDate>,
    pub confirmed: Option<NaiveDate>,
    pub submitted: Option<NaiveDate>,
    pub canceled: Option<NaiveDate>,
    pub last_reminder: Option<NaiveDate>,
}

/// A review listed on the site's "Send Thank You Notes" page: confirmed or
/// received, and not yet thanked by the site for that.
#[derive(Clone, Debug, Serialize)]
pub struct Unthanked {
    pub review_id: String,
    pub status_raw: String,
    pub state: String,
    pub date: Option<NaiveDate>,
    /// "Doe, Jane (12345)".
    pub reviewer: String,
    /// Submission number with version, e.g. "26-1234.1".
    pub paper: String,
    /// Name of the "for agreeing to review" box, if offered.
    pub accept_box: Option<String>,
    /// Name of the "for submitting a review" box, if offered.
    pub review_box: Option<String>,
}

/// A review listed on the site's "Send Review Reminders" or "Request Review
/// Confirmations" page.
#[derive(Clone, Debug, Serialize)]
pub struct SiteItem {
    pub review_id: String,
    /// Name of its box on the page ("Include3").
    pub checkbox: String,
    /// "Doe, Jane (12345)".
    pub reviewer: String,
    /// Submission number with version, e.g. "26-1234.1".
    pub paper: String,
    /// Reminders: the review status, with the due date.
    pub status_raw: String,
    pub due: Option<NaiveDate>,
    /// Reminders: days overdue (negative before the due date).
    /// Confirmations: days since the review was requested.
    pub days: Option<i64>,
    /// Reminders or confirmation requests already sent, oldest first.
    pub previous: Vec<NaiveDate>,
}

/// One answer in a review form ("Comments to the author", …).
#[derive(Clone, Debug, Serialize)]
pub struct Answer {
    pub question: String,
    pub answer: String,
}

/// A submitted review as the editor sees it on Review Details.
#[derive(Clone, Debug, Serialize)]
pub struct ReviewText {
    pub review_id: String,
    pub reviewer: String,
    pub form: String,
    pub answers: Vec<Answer>,
    /// Files attached to the review (PDF of the comments, …).
    pub attachments: Vec<FileLink>,
}

/// An editor listed on a paper's Contact page ("Handlers of the submission").
#[derive(Clone, Debug, Serialize)]
pub struct Handler {
    pub name: String,
    /// "Senior Editor", "Associate Editor", …
    pub role: String,
    pub pin: String,
    pub email: String,
    /// What the page puts in the To field: "Jane Doe <jane.doe@example.org>".
    pub address: String,
}

/// A file the site offers for download, opened with `command`.
#[derive(Clone, Debug, Serialize)]
pub struct FileLink {
    /// "Attachment to the Comments to the Author", "Manuscript", …
    pub label: String,
    /// "Pdf file, 573 KB", …
    pub about: String,
    pub command: String,
}

/// The reviews of a paper a reviewer may read ("Inspect the reviews").
#[derive(Clone, Debug, Default, Serialize)]
pub struct Inspection {
    pub number: String,
    pub title: String,
    pub authors: String,
    pub current_version: String,
    pub current_status: String,
    pub kind: String,
    pub versions: Vec<VersionReviews>,
}

#[derive(Clone, Debug, Serialize)]
pub struct VersionReviews {
    pub heading: String,
    pub reviews: Vec<SharedReview>,
    pub decisions: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SharedReview {
    pub review_id: String,
    pub reviewer_no: String,
    pub recommendation: String,
    pub comments: String,
    /// Your own review (shown in bold and linked on the site).
    pub mine: bool,
}

/// One question of a review form, as the page shows it.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct FormField {
    pub name: String,
    /// "radio", "checkbox", "textarea", "text", "select" or "file".
    pub kind: String,
    /// The section it is in (from the page's hidden `_start<Section>` marks).
    pub section: String,
    pub label: String,
    /// The rest of the question's text (limits, points to include, …).
    pub help: String,
    pub options: Vec<FormOption>,
    /// The current value: the chosen option, "Yes"-like value of a ticked box, or the text.
    pub value: String,
    /// The message the page shows when it is left empty (None: optional).
    pub required: Option<String>,
    pub max_len: Option<usize>,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct FormOption {
    pub value: String,
    pub label: String,
}

/// A review form (reviewform.pl), read generically: every journal and
/// conference has its own questions.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ReviewForm {
    pub review_id: String,
    pub title: String,
    /// "Submission number and version" as shown.
    pub number: String,
    pub fields: Vec<FormField>,
    pub can_save: bool,
    pub can_submit: bool,
    /// "Send me a copy of the review by e-mail upon submission" is offered.
    pub copy_box: Option<String>,
}

/// A review invitation to accept or decline (confirmreview.pl).
#[derive(Clone, Debug, Default, Serialize)]
pub struct Invitation {
    pub review_id: String,
    pub number: String,
    pub title: String,
    pub authors: String,
    pub kind: String,
    pub requested_by: String,
    pub deadline: String,
    pub keywords: String,
    pub abstract_text: String,
    /// The Download command of the manuscript, if listed.
    pub manuscript_cmd: String,
    /// Conferences: the confidentiality agreement to tick before accepting (empty: none).
    pub agreement: String,
    /// Conferences: when the review was requested.
    pub requested_on: String,
}

/// A conference where you review, from the site's Access page.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Conference {
    /// "CDC 2026"
    pub name: String,
    /// The "Enter" command ("LoginAs_Reviewer_155").
    pub command: String,
    /// "Reviewer of submission 360, 428, …"
    pub about: String,
}

/// One row of the Reviewer's workspace: a review requested from you.
#[derive(Clone, Debug, Serialize)]
pub struct Assignment {
    /// The journal's code, or "conf:<ConfID>" for a conference.
    pub journal: String,
    /// The conference's name ("CDC 2026"), or the journal's name for a row of
    /// another site; empty for a journal of the site logged in.
    pub venue: String,
    /// The site the row comes from (host name), set when the list is read.
    pub site: String,
    pub review_id: String,
    pub reviewer_no: String,
    pub requested_by: String,
    /// "Associate Editor, 12345"
    pub requester_role: String,
    pub requester_email: String,
    pub authors: String,
    pub title: String,
    pub submission_id: String,
    pub number: String,
    pub version: String,
    pub kind: String,
    pub status_raw: String,
    pub state: String,
    pub state_date: Option<NaiveDate>,
    pub due: Option<NaiveDate>,
    pub reminders: u8,
    pub overdue: bool,
    pub recommendation: String,
    /// Links in the row other than the title and "Inspect" (not yet supported).
    pub other_actions: Vec<String>,
    /// "Inspect the reviews" is offered (your review was submitted).
    pub can_inspect: bool,
    /// The title link: the submission data and files popup.
    pub details_cmd: String,
}

/// One of PaperPlaza's tags on a paper (editor's submissions list): a
/// coloured box with a short label; its memo and scope are read on demand.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Tag {
    pub id: String,
    /// The colour's name as the site's tag box names it ("Lime").
    pub name: String,
    pub background: String,
    pub color: String,
    pub label: String,
}

/// What the site's box shows for one tag (Label, Memo, Scope, …), in order.
#[derive(Clone, Debug, Default, Serialize)]
pub struct TagDetails {
    pub id: String,
    pub label: String,
    pub memo: String,
    pub scope: String,
    /// Every line of the box, as shown.
    pub lines: Vec<[String; 2]>,
    /// "My eyes only": the only tags Docket changes or deletes.
    pub private: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Paper {
    /// Submission ID as used in hidden fields, e.g. "26-1234".
    pub id: String,
    /// Number with version, e.g. "26-1234.1".
    pub number: String,
    pub reviews_cmd: String,
    pub kind: String,
    pub status: String,
    pub received: String,
    pub latest_decision: String,
    pub next_due: String,
    pub editor: String,
    pub handled_by: String,
    pub authors: String,
    pub title: String,
    /// The title link of the workspace: downloads the manuscript of this version.
    pub download_cmd: String,
    /// PaperPlaza's tags on the paper.
    pub tags: Vec<Tag>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Review {
    pub paper_id: String,
    pub paper_title: String,
    pub reviews_cmd: String,
    pub version: String,
    pub reviewer_no: String,
    pub reviewer: String,
    pub first_name: String,
    pub last_name: String,
    pub pin: String,
    pub review_id: String,
    pub details_cmd: String,
    pub status_raw: String,
    pub state: String,
    pub state_date: Option<NaiveDate>,
    pub due: Option<NaiveDate>,
    pub reminders: u8,
    pub thanked: bool,
    pub overdue: bool,
    pub recommendation: String,
    /// Empty for the paper's own reviews; the earlier submission's number
    /// (e.g. "25-5678") for the reviews listed under "Previous Submission".
    pub from_submission: String,
    /// What the paper's log records as sent to the reviewer about this
    /// review, oldest first (read only for papers with an open review).
    pub sent: Vec<Sent>,
}

/// A dated event of a paper's Log page: "submitted", "assigned",
/// "requested", "accepted", "declined", "confirm" (confirmation request),
/// "reminder" (review reminder), "message", "canceled", "received" (review
/// submitted), "status" (the paper's new status in `text`), "decision"
/// (publication or ad hoc decision: the new status in `text`), "version"
/// (the new current version in `text`) or "final" (the version number given
/// to the final manuscript). `review_id` and `pin` when the event
/// names them.
#[derive(Clone, Debug, Serialize, serde::Deserialize, PartialEq)]
pub struct LogEvent {
    pub date: NaiveDate,
    pub kind: String,
    #[serde(default)]
    pub review_id: String,
    #[serde(default)]
    pub pin: String,
    #[serde(default)]
    pub text: String,
}

/// A confirmation request or a message to a reviewer, from the paper's log.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Sent {
    pub date: NaiveDate,
    /// "confirm" (the site's confirmation request) or "message" (Contact the reviewer).
    pub kind: &'static str,
    /// The message's subject (empty for confirmation requests).
    pub subject: String,
}

/// "Name (PIN)", possibly followed by marks the site adds (e.g. "§").
static NAME_PIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.*?)\s*\((\d+)\)[^\p{L}\p{N}()]*$").unwrap());
static STATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*([A-Za-z][A-Za-z ]*?)\s+on\s+([A-Z][a-z]+ \d{1,2}, \d{4})(\**)(TH)?").unwrap());
static DUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"Due on ([A-Z][a-z]+ \d{1,2}, \d{4})").unwrap());

pub fn parse_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim(), "%B %d, %Y").ok()
}

/// The kind of title, for filtering: "prof", "dr", "mr", "ms" (Ms., Miss),
/// "mrs", "other" (Dipl., …) or "none". Spellings vary ("DR", "Dr..", "Herr.").
pub fn title_group(title: &str) -> &'static str {
    let t: String = title.chars().filter(|c| c.is_alphabetic()).collect::<String>().to_lowercase();
    match t.as_str() {
        "" => "none",
        "prof" | "professor" => "prof",
        "dr" => "dr",
        "mr" | "herr" | "monsieur" => "mr",
        "ms" | "miss" => "ms",
        "mrs" => "mrs",
        _ => "other",
    }
}

/// "Doe, Jane (12345)" -> ("Doe, Jane", "12345")
pub fn split_name_pin(s: &str) -> (String, String) {
    match NAME_PIN.captures(s.trim()) {
        Some(c) => (c[1].trim().to_string(), c[2].to_string()),
        None => (s.trim().to_string(), String::new()),
    }
}

/// "Doe, Jane" -> ("Jane", "Doe")
pub fn split_first_last(name: &str) -> (String, String) {
    match name.split_once(',') {
        Some((last, first)) => (first.trim().to_string(), last.trim().to_string()),
        None => (String::new(), name.trim().to_string()),
    }
}

pub struct StatusInfo {
    pub state: String,
    pub date: Option<NaiveDate>,
    pub due: Option<NaiveDate>,
    pub reminders: u8,
    pub thanked: bool,
}

/// Parses review status cells such as
/// "Confirmed on September 2, 2026**TH. Due on October 6, 2026".
pub fn parse_status(raw: &str) -> StatusInfo {
    let mut info = StatusInfo { state: raw.trim().to_string(), date: None, due: None, reminders: 0, thanked: false };
    if let Some(c) = STATE.captures(raw) {
        info.state = c[1].trim().to_string();
        info.date = parse_date(&c[2]);
        info.reminders = c.get(3).map_or(0, |m| m.as_str().len() as u8);
        info.thanked = c.get(4).is_some();
    }
    if let Some(c) = DUE.captures(raw) {
        info.due = parse_date(&c[1]);
    }
    info
}

/// False once a review is canceled, declined, received or submitted.
pub fn state_is_open(state: &str) -> bool {
    let s = state.to_lowercase();
    !["canceled", "cancelled", "received", "declined", "submitted"].iter().any(|p| s.starts_with(p))
}

impl Review {
    pub fn is_open(&self) -> bool {
        state_is_open(&self.state)
    }

    /// A review of `version` of the paper itself (not of a previous submission).
    pub fn of_version(&self, version: &str) -> bool {
        self.from_submission.is_empty() && self.version == version
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses() {
        let s = parse_status("Confirmed on September 2, 2026**TH. Due on October 6, 2026");
        assert_eq!(s.state, "Confirmed");
        assert_eq!(s.date, NaiveDate::from_ymd_opt(2026, 9, 2));
        assert_eq!(s.due, NaiveDate::from_ymd_opt(2026, 10, 6));
        assert_eq!(s.reminders, 2);
        assert!(s.thanked);
        let s = parse_status("Received on October 19, 2026*TH");
        assert_eq!((s.state.as_str(), s.reminders, s.due), ("Received", 1, None));
        let s = parse_status("Canceled on September 1, 2026");
        assert_eq!(s.state, "Canceled");
    }

    #[test]
    fn names() {
        assert_eq!(split_name_pin("Doe, Jane (12345)"), ("Doe, Jane".into(), "12345".into()));
        // Marks the site puts after the PIN are not part of the name.
        assert_eq!(split_name_pin("Doe, Jane C. (12345)§"), ("Doe, Jane C.".into(), "12345".into()));
        assert_eq!(split_name_pin("Doe, Jane (12345) § *"), ("Doe, Jane".into(), "12345".into()));
        assert_eq!(split_first_last(&split_name_pin("Åberg, Jane (12345)§").0), ("Jane".into(), "Åberg".into()));
        assert_eq!(split_name_pin("Doe, Jane (12345) (Chair)"), ("Doe, Jane (12345) (Chair)".into(), String::new()), "words after the PIN are kept");
        assert_eq!(split_first_last("Smith, Ann B."), ("Ann B.".into(), "Smith".into()));
        let groups: Vec<&str> = ["Prof.", "Dr.", "DR", "Dr..", "Mr.", "Herr.", "Ms.", "Miss", "Mrs.", "Dipl.", ""].iter().map(|t| title_group(t)).collect();
        assert_eq!(groups, ["prof", "dr", "dr", "dr", "mr", "mr", "ms", "ms", "mrs", "other", "none"]);
    }
}

/// A file on a submission's Files page (Submissions menu → Files).
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct PaperFile {
    /// "02" as the page shows it.
    pub version: String,
    pub when: String,
    /// "Manuscript file", "Author's response", "Supplementary material", …
    pub kind: String,
    pub extension: String,
    pub size: String,
    /// The Download command.
    pub command: String,
}

/// One item of a paper's Archive (Submissions menu → Archive): a decision,
/// a draft decision, an e-mail or message sent through the site, a cover note.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ArchiveItem {
    pub id: String,
    /// As shown ("August 7, 2026 13:27").
    pub when: String,
    /// Sortable: "2026-08-07 13:27" (empty if it could not be read).
    pub stamp: String,
    pub version: String,
    pub description: String,
    pub user: String,
    /// "decision", "draft", "email", "message" or "other".
    pub kind: &'static str,
    /// The item's own fields (label, text), as on its details window.
    pub fields: Vec<(String, String)>,
    /// Why its details could not be read.
    pub error: String,
}

/// A paper's Publication Decision page (Submissions menu → Decision).
#[derive(Clone, Debug, Default, Serialize)]
pub struct DecisionPage {
    /// What the page says of the current draft, e.g. "Draft 3. Saved by …" or
    /// "No draft decision found".
    pub status: String,
    /// The current draft's number (0: none).
    pub current: u32,
    /// The page has a formal report for the authors, and requires it.
    pub has_report: bool,
    pub report_required: bool,
    pub report: String,
    /// The decisions offered, as the site writes them ("Reject [4]", …).
    pub decisions: Vec<String>,
    pub decision: String,
    /// The site's form letters for the cover message.
    pub letters: Vec<String>,
    pub cover: String,
    pub note: String,
    pub questions: Vec<DecisionQuestion>,
    /// Who "Save … and send an e-mail notification" can notify.
    pub handlers: Vec<DecisionHandler>,
    /// Earlier drafts and their confidential notes ("Proposed Decisions").
    pub drafts: Vec<DecisionDraftEntry>,
    /// The corresponding author as the page's header marks them ("Doe, Jane*").
    pub corresponding: String,
    /// Number a new draft gets, and the draft "Save and send" writes.
    pub new_draft: Option<u32>,
    pub notify_draft: Option<u32>,
}

/// A yes/no question of the page, e.g. "Should this paper be considered for a prize?".
#[derive(Clone, Debug, Default, Serialize)]
pub struct DecisionQuestion {
    pub index: u32,
    pub text: String,
    pub checked: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DecisionHandler {
    pub pin: String,
    /// "Doe, Jane, Senior Editor".
    pub label: String,
    pub checked: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DecisionDraftEntry {
    pub number: u32,
    pub decision: String,
    pub by: String,
    pub when: String,
    pub note: String,
}

/// A draft decision to save (see Session::save_decision).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct DecisionDraft {
    pub decision: String,
    pub report: Option<String>,
    pub cover: String,
    #[serde(default)]
    pub note: String,
    /// Indexes of the questions answered yes.
    #[serde(default)]
    pub yes: Vec<u32>,
    /// PINs to notify (with `notify`).
    #[serde(default)]
    pub mail_to: Vec<String>,
    #[serde(default)]
    pub notify: bool,
    /// Overwrite the current draft instead of saving a new one.
    #[serde(default)]
    pub overwrite: bool,
}

/// A person found by the delegate page's *Look up* (surname search).
#[derive(Clone, Debug, Default, Serialize)]
pub struct DelegateCandidate {
    pub pin: String,
    pub name: String,
    /// Affiliation and country, as listed.
    pub about: String,
}

/// A conference's "Manage Review Delegate Assignment" page (mngdelegate.pl).
#[derive(Clone, Debug, Default, Serialize)]
pub struct DelegatePage {
    pub review_id: String,
    pub number: String,
    pub title: String,
    /// The delegate saved on the review and how the page names them
    /// ("Name, e-mail"); empty when there is none.
    pub pin: String,
    pub who: String,
    /// "No delegate reviewer assigned", "Not yet invited", …
    pub history: String,
    /// What the site says it just did ("The delegate's PIN was successfully saved").
    pub message: String,
    /// The PIN in the box and whom *Check* found for it.
    pub checked_pin: String,
    pub checked: String,
    pub results: Vec<DelegateCandidate>,
    pub can_save: bool,
    pub can_delete: bool,
    /// The invitation panel is offered (a delegate saved, the invitation not yet sent).
    pub can_invite: bool,
}
