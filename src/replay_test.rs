//! Drives `Session` against a local server that replays pages saved from
//! PaperPlaza, and checks what the client posts. The saved pages contain
//! confidential review data, so they are not part of the repository, and
//! neither is what the tests expect to read from them (names, numbers, texts):
//! that is in `expected.json` beside the pages, in the format of
//! `tests/replay-expected.example.json`.
//!
//!   DOCKET_CAPTURES=/path/to/saved/pages cargo test -- --include-ignored --test-threads=1

use crate::model::RoleKind;
use crate::papercept::{ContactOptions, Session};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// `$DOCKET_CAPTURES/expected.json`.
fn expected() -> &'static Value {
    static EXPECTED: OnceLock<Value> = OnceLock::new();
    EXPECTED.get_or_init(|| {
        let dir = std::env::var("DOCKET_CAPTURES").expect("DOCKET_CAPTURES is not set");
        let path = format!("{dir}/expected.json");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e} (see tests/replay-expected.example.json)"));
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path}: {e}"))
    })
}

/// The expected value at `path` ("paper.id").
pub(crate) fn xv(path: &str) -> &'static Value {
    let v = path.split('.').fold(expected(), |v, k| &v[k]);
    assert!(!v.is_null(), "expected.json has no '{path}'");
    v
}

pub(crate) fn x(path: &str) -> String {
    match xv(path) {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

pub(crate) fn xn(path: &str) -> usize {
    xv(path).as_u64().unwrap_or_else(|| panic!("'{path}' is not a number")) as usize
}

pub(crate) fn xs(path: &str) -> Vec<String> {
    xv(path).as_array().unwrap_or_else(|| panic!("'{path}' is not a list")).iter().map(|v| v.as_str().unwrap_or_default().to_string()).collect()
}

#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub method: String,
    pub path: String,
    pub content_type: String,
    pub body: Vec<u8>,
}

pub(crate) fn serve(dir: String) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (seen2, base2) = (seen.clone(), base.clone());
    // Commands naming one paper or review ("Reviews<paper>", …) and the saved page each opens.
    let named: HashMap<String, String> = xv("replay").as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect();
    // A conference's delegate page: each command answered with the page saved after it.
    let delegate: HashMap<String, String> = [("CheckPIN.x", "check"), ("SaveDelegatePIN.x", "save"), ("DeleteDelegate.x", "delete"), ("Lookup.x", "lookup")]
        .iter()
        .filter_map(|(c, k)| xv("delegate").get(*k).and_then(|v| v.as_str()).map(|f| (c.to_string(), f.to_string())))
        .collect();
    std::thread::spawn(move || {
        for mut rq in server.incoming_requests() {
            let mut body = Vec::new();
            rq.as_reader().read_to_end(&mut body).unwrap();
            let ct = rq
                .headers()
                .iter()
                .find(|h| h.field.equiv("Content-Type"))
                .map(|h| h.value.to_string())
                .unwrap_or_default();
            let path = rq.url().to_string();
            let s = Seen { method: rq.method().to_string(), path: path.clone(), content_type: ct, body: body.clone() };
            seen2.lock().unwrap().push(s);
            let text = String::from_utf8_lossy(&body).to_string();
            let cmd = text
                .split('&')
                .find_map(|kv| kv.strip_prefix("Command="))
                .map(str::to_string)
                .or_else(|| multipart_value(&text, "Command"))
                .unwrap_or_default();
            let file = match (path.as_str(), cmd.as_str()) {
                (_, c) if named.contains_key(c) => named[c].as_str(),
                (p, c) if p.ends_with("/mngdelegate.pl") && delegate.contains_key(c) => delegate[c].as_str(),
                (p, _) if p.ends_with("/conferences/scripts/start.pl") && rq.method().as_str() == "GET" => "START",
                (p, "Login.x") if p.ends_with("/conferences/scripts/start.pl") => "Log in.html",
                (p, "Login.x") if p.ends_with("/conferences/scripts/login.pl") => "Access page.html",
                // A second journal (L-CSS) answered with the same pages, for the "All journals" list.
                (p, _) if p.contains("/journals/tac/scripts/login.pl?PIN=") || p.contains("/journals/cssl/scripts/login.pl?PIN=") => "IEEE-TAC Access Page.html",
                (_, "AccessReviewerspace") => "Reviewer's Workspace.html",
                (p, "" | "Next") if p.ends_with("/reviewerspace.pl") => {
                    if text.contains("ShowAll=ON") { "Reviewer's Workspace 2.html" } else { "Reviewer's Workspace.html" }
                }
                (_, "Access_597_4" | "Workspace") => "Workspace.html",
                // The workspace form sent back (its settings changed).
                (p, "") if p.ends_with("/workspace.pl") => "Workspace.html",
                (_, "Reviews") => "Manage Reviews.html",
                (_, "ContactReviewer") => "Contact the Reviewer.html",
                (_, "Contact") => "Contact One or Several Editorial Staff Members.html",
                (_, "Reminders") => "Manage Reminders and Thanks.html",
                (_, "SendThankYouNotesAll") => "Send Thank You Notes.html",
                // The page after sending was not saved; the list is read again from the workspace.
                (_, "SendThankYouNotes" | "SendReminders") => "Manage Reminders and Thanks.html",
                (_, "SendRemindersAll") => "Send Review Reminders.html",
                (_, "RequestConfirmationsAll") => "Request Review Confirmations.html",
                (_, "RequestReview") => "Request a Review.html",
                (_, "Log") => "Log report.html",
                // The decision page; the page after saving was not saved: the same page is answered.
                (_, "ManageDecision" | "LoadFormLetter") => "Publication Decision_v1.html",
                (_, c) if c.starts_with("SaveAsDraft") || c.starts_with("SaveAndSendAs") => "Publication Decision_v1.html",
                (p, _) if p.ends_with("decision_aja.pl") => "VERSION",
                (_, "Details") => "Database Entry of IEEE-TAC Submission 26-2586. - Details.html",
                (_, "Reviewers") => "Reviewers List - 2.html",
                (p, _) if p.contains("/pins.pl?") && p.contains("AddReviewers=ON") => "Add PINs to Your Reviewers List.html",
                (p, _) if p.ends_with("/pins.pl") && text.contains("SubmitAddToReviewersList=") => "Add PINs to Your Reviewers List - after adding.html",
                (p, "Search") if p.ends_with("/pins.pl") && text.contains("SearchIn=PIN") => "Add PINs to Your Reviewers List-results.html",
                (p, "Search" | "Next") if p.ends_with("/pins.pl") => "Add PINs to Your Reviewers List - results .html",
                (_, "SendMessage") => "Manage Reviews.html",
                (p, _) if p.ends_with("reviews_aja.pl") => "AJAX",
                _ => "NOTFOUND",
            };
            if file == "PDF" {
                let resp = tiny_http::Response::from_data(b"%PDF-1.4 test".to_vec())
                    .with_header("Content-Type: application/pdf".parse::<tiny_http::Header>().unwrap());
                rq.respond(resp).unwrap();
                continue;
            }
            let html = match file {
                "START" => START.to_string(),
                "AJAX" => "2026-11-03 10:00:00&October 13, 2026".to_string(),
                "VERSION" => "None found".to_string(),
                "NOTFOUND" => "<html><title>Not found</title></html>".to_string(),
                f => {
                    let bytes = std::fs::read(format!("{dir}/{f}")).unwrap();
                    encoding_rs::WINDOWS_1252.decode(&bytes).0.into_owned()
                }
            };
            let html = html.replace("https://css.paperplaza.net", &base2).replace("http://css.paperplaza.net", &base2)
                .replace("https://controls.papercept.net", &base2).replace("http://controls.papercept.net", &base2);
            // The saved Request a Review page is of another paper: served as the paper's own.
            let html = if file == "Request a Review.html" { html.replace(&x("request_page.paper"), &x("paper.id")) } else { html };
            // The saved Archive pages are of another paper too.
            // (as the submission asked for, which "Go to" may have opened).
            let asked = text
                .split('&')
                .find_map(|kv| kv.strip_prefix("Submission_ID="))
                .map(str::to_string)
                .or_else(|| multipart_value(&text, "Submission_ID"))
                .unwrap_or_else(|| x("paper.id"));
            let html = if file.starts_with("Archive Items") { html.replace(&x("archive.paper"), &asked) } else { html };
            let (bytes, _, _) = encoding_rs::WINDOWS_1252.encode(&html);
            let resp = tiny_http::Response::from_data(bytes.into_owned())
                .with_header("Content-Type: text/html; charset=windows-1252".parse::<tiny_http::Header>().unwrap());
            rq.respond(resp).unwrap();
        }
    });
    (base, seen)
}

fn multipart_value(body: &str, name: &str) -> Option<String> {
    let key = format!("name=\"{name}\"\r\n\r\n");
    let i = body.find(&key)? + key.len();
    Some(body[i..].split("\r\n--").next()?.to_string())
}

const START: &str = r#"<html><head><title>Start</title></head><body>
<form method="POST" name="start" action="https://css.paperplaza.net/conferences/scripts/start.pl">
<input type="checkbox" name="Command" value="ON" style="display:none">
<script>function command(arg){ document.forms[0].Command.checked = true; document.forms[0].Command.value = arg + '.x'; document.forms[0].submit(); }</script>
<a href="javascript:command('Login')">Log in</a>
<input type="hidden" name="Fields" value="Command,SPW,Home,Login,Refresh">
<input type="hidden" name="Hash" value="h0"><input type="hidden" name="Hidden" value="SPW"><input type="hidden" name="SPW" value="">
</form></body></html>"#;


/// Logs in and opens the Associate Editor workspace.
fn editor(base: &str, viewer: bool) -> Session {
    let mut s = Session::new(None, viewer).unwrap().with_portal(&format!("{base}/conferences/scripts/"));
    s.login("someone@example.org", "x").unwrap();
    s.enter_journal("tac").unwrap();
    s.enter_role("Access_597_4").unwrap();
    s
}

fn the_paper(s: &mut Session) -> crate::model::Paper {
    let id = x("paper.id");
    s.load_papers(false).unwrap().into_iter().find(|p| p.id == id).unwrap()
}

#[test]
#[ignore]
fn replay() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else {
        eprintln!("DOCKET_CAPTURES not set; skipping");
        return;
    };
    let (base, seen) = serve(dir);
    let mut s = Session::new(None, false).unwrap().with_portal(&format!("{base}/conferences/scripts/"));

    s.login("someone@example.org", "pa&ss word").unwrap();
    {
        let log = seen.lock().unwrap();
        let login = &log[2];
        let body = String::from_utf8_lossy(&login.body);
        assert!(login.path.ends_with("/conferences/scripts/login.pl"), "{}", login.path);
        assert!(body.contains("LoginId=someone%40example.org"), "{body}");
        assert!(body.contains("Password=pa%26ss+word"), "{body}");
        assert!(body.contains("Command=Login.x"), "{body}");
        assert!(body.contains("Hash=0645e3c622c8b73943684df133306f69"), "{body}");
    }
    assert!(s.journals.iter().any(|j| j.code == "tac"));

    s.enter_journal("tac").unwrap();
    let roles: Vec<_> = s.roles.iter().map(|r| (r.label.as_str(), r.command.as_str(), r.kind)).collect();
    assert_eq!(roles, [("Associate Editor", "Access_597_4", RoleKind::Editor), ("Reviewer", "AccessReviewerspace", RoleKind::Reviewer)]);

    // Reviewer workspace: no current items; "Show all items" lists them all.
    s.enter_role("AccessReviewerspace").unwrap();
    assert!(s.load_assignments(false).unwrap().is_empty());
    let mine = s.load_assignments(true).unwrap();
    assert_eq!(mine.len(), xn("reviewer.items"));
    {
        let log = seen.lock().unwrap();
        let show_all = log.iter().find(|x| {
            let b = String::from_utf8_lossy(&x.body);
            x.path.ends_with("/reviewerspace.pl") && b.contains("ShowAll=ON") && !b.contains("Command=")
        });
        let body = String::from_utf8_lossy(&show_all.expect("ShowAll posted like the checkbox's form.submit()").body).to_string();
        assert!(body.contains("Hash=5fd5e154244b5d56d3aafb213e850b98"), "{body}");
    }
    let a = mine.iter().find(|a| a.review_id == x("reviewer.canceled.id")).unwrap();
    assert_eq!(
        (a.requested_by.clone(), a.requester_role.clone(), a.requester_email.clone()),
        (x("reviewer.canceled.requested_by"), x("reviewer.canceled.requester_role"), x("reviewer.canceled.requester_email"))
    );
    assert_eq!((a.number.clone(), a.version.as_str(), a.state.as_str()), (x("reviewer.canceled.number"), "1", "Canceled"));
    assert!(a.title.starts_with(&x("reviewer.canceled.title_start")));
    let sub = mine.iter().find(|a| a.review_id == x("reviewer.submitted.id")).unwrap();
    assert_eq!((sub.state.as_str(), sub.recommendation.clone(), sub.overdue), ("Submitted", x("reviewer.submitted.recommendation"), false));
    assert_eq!(mine.iter().filter(|a| a.state == "Submitted").count(), xn("reviewer.submitted_count"));

    // Back to the editor role: its command is only on the journal Access page.
    s.enter_role("Access_597_4").unwrap();
    {
        let log = seen.lock().unwrap();
        let body = String::from_utf8_lossy(&log.last().unwrap().body).to_string();
        assert!(body.contains("Command=Access_597_4&") || body.ends_with("Command=Access_597_4"), "{body}");
    }

    let papers = s.load_papers(false).unwrap();
    assert_eq!(papers.len(), xn("papers"));
    let paper = papers.iter().find(|p| p.id == x("paper.id")).unwrap();
    assert_eq!(paper.status, "Under review");
    let reviews = s.load_reviews(paper).unwrap();
    assert_eq!(reviews.len(), xn("paper.reviews"));
    {
        let log = seen.lock().unwrap();
        let last = log.last().unwrap();
        assert!(last.path.ends_with("/journals/tac/scripts/workspace.pl"), "{}", last.path);
        assert!(String::from_utf8_lossy(&last.body).contains(&format!("Command={}", x("paper.reviews_cmd"))));
    }

    // Contact: the saved details and contact pages are those of one (canceled) review.
    let canceled = reviews.iter().find(|r| r.review_id == x("paper.canceled_review.id")).unwrap().clone();
    let subject = format!("IEEE-TAC {}: hello", paper.id);
    let out = s.contact_reviewer(&canceled, &subject, "", "Dear Università,\nsecond line", &ContactOptions::default(), None).unwrap();
    assert!(out.starts_with("Sent"), "{out}");
    {
        let log = seen.lock().unwrap();
        let send = log.iter().rev().find(|x| x.path.ends_with("contactreviewer.pl")).unwrap();
        assert!(send.content_type.starts_with("multipart/form-data"), "{}", send.content_type);
        let body = &send.body;
        let contains = |needle: &[u8]| body.windows(needle.len()).any(|w| w == needle);
        assert!(contains(b"name=\"Command\"\r\n\r\nSendMessage\r\n"));
        assert!(contains(format!("name=\"Review_ID\"\r\n\r\n{}\r\n", canceled.review_id).as_bytes()));
        assert!(contains(format!("name=\"Subject\"\r\n\r\n{subject}\r\n").as_bytes()));
        assert!(contains(b"Dear Universit\xe0,\r\nsecond line"), "message must be windows-1252 with CRLF");
        assert!(contains(b"name=\"Attachment\"; filename=\"\""));
        assert!(contains(b"name=\"Hash\"\r\n\r\n4934737cdcf2c388ec002e471c5cd71f\r\n"));
        assert!(!contains(b"name=\"DoNotArchive\""));
    }

    // Cancel an open review: the replay serves the details page of the
    // canceled one, so the safety check must refuse and CancelReview must
    // never be posted.
    let open = reviews.iter().find(|r| r.review_id == x("paper.open_review")).unwrap().clone();
    let err = s.cancel_review(&open).unwrap_err().to_string();
    assert!(err.contains("wrong review"), "{err}");
    assert!(!seen.lock().unwrap().iter().any(|x| String::from_utf8_lossy(&x.body).contains("Command=CancelReview")));

    // A canceled review is not cancelled again.
    let err = s.cancel_review(&canceled).unwrap_err().to_string();
    assert!(err.contains("Canceled on"), "{err}");

    // Deadline extension uses the site's AJAX call (the replay answers with a fixed date).
    let out = s.extend_deadline(&open, 7).unwrap();
    assert_eq!(out, "New due date: October 13, 2026");
    {
        let log = seen.lock().unwrap();
        let x = log.last().unwrap();
        let body = String::from_utf8_lossy(&x.body);
        assert!(x.path.ends_with("/journals/tac/scripts/reviews_aja.pl"));
        assert!(body.starts_with("Token=") && body.ends_with(&format!("&ExtendDeadline=ON&ReviewID={}&Extension=7", open.review_id)), "{body}");
    }
    assert!(s.extend_deadline(&canceled, 7).is_err());
    assert!(s.extend_deadline(&open, 5).is_err());
}

/// Viewer mode: pages can be read, but no change ever leaves the client.
#[test]
#[ignore]
fn viewer_mode() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let (base, seen) = serve(dir);
    let mut s = editor(&base, true);
    let paper = the_paper(&mut s);
    let reviews = s.load_reviews(&paper).unwrap();
    let open = reviews.iter().find(|r| r.review_id == x("paper.open_review")).unwrap().clone();
    let canceled = reviews.iter().find(|r| r.review_id == x("paper.canceled_review.id")).unwrap().clone();
    let before = seen.lock().unwrap().len();

    let blocked = |e: anyhow::Error| e.downcast_ref::<crate::http::ViewerMode>().is_some() || format!("{e:#}").contains("viewer mode");
    assert!(blocked(s.extend_deadline(&open, 7).unwrap_err()));
    assert!(blocked(s.contact_reviewer(&canceled, "s", "", "m", &ContactOptions::default(), None).unwrap_err()));
    assert!(blocked(s.request_reviews(&paper, &["1".into()], &Default::default()).unwrap_err()));
    // cancel_review reads first (allowed), then the CancelReview click is refused.
    let err = s.cancel_review(&open).unwrap_err();
    assert!(format!("{err:#}").contains("wrong review") || blocked(err), "the replay serves the wrong details page, or viewer mode stops it");
    let sent = seen.lock().unwrap()[before..].to_vec();
    for x in &sent {
        let b = String::from_utf8_lossy(&x.body);
        let cmd = b.split('&').find_map(|kv| kv.strip_prefix("Command=")).unwrap_or("");
        let changes = ["CancelReview", "UnCancelReview", "SendMessage", "ContactReviewer", "SendReviewReminder", "RegisterAsConfirmed", "SendReviewCancellationNotice", "SendThankYouNotes", "SendReminders"];
        assert!(!changes.contains(&cmd), "viewer mode sent {cmd}: {}", x.path);
        assert!(!x.path.ends_with("_aja.pl"), "viewer mode sent an AJAX change");
        assert!(!x.content_type.starts_with("multipart"), "viewer mode sent a multipart form");
    }

    // The Reviewers list on Request a Review is readable in viewer mode.
    let (info, cands) = s.load_candidates(&paper).unwrap();
    assert_eq!(info.authors.len(), xn("paper.authors.count"));
    assert_eq!((info.authors[0].name.clone(), info.authors[0].pin.clone()), (x("paper.authors.first_name"), x("paper.authors.first_pin")));
    assert!(info.authors.iter().any(|a| a.affiliation == x("paper.authors.affiliation")));
    assert_eq!(info.keywords, xs("paper.keywords"));
    assert!(cands[0].score >= cands[10].score && cands[0].available && cands[0].conflict.is_none());
    // People sharing an author's affiliation are flagged.
    let word = x("paper.authors.affiliation_word");
    let same: Vec<_> = cands.iter().filter(|c| c.affiliation.to_lowercase().contains(&word)).collect();
    assert!(!same.is_empty() && same.iter().all(|c| c.conflict.is_some()), "{} people at {word}, not all flagged", same.len());
    assert_eq!(cands.len(), xn("candidates.count"));
    // Titles as given ("Prof.", "Dr.", …); some people give none.
    let group = |g: &str| cands.iter().filter(|c| crate::model::title_group(&c.title) == g).count();
    assert!(["prof", "dr", "mr", "none"].iter().all(|g| group(g) > 0), "titles were not read");
    let c = cands.iter().find(|c| c.pin == x("candidates.keyword_match.pin")).unwrap();
    assert!(c.available && c.matches == [x("candidates.keyword_match.keyword")], "{:?}", c.matches);
    assert!(!cands.iter().find(|c| c.pin == x("candidates.unavailable_pin")).unwrap().available);

    // A schedule checked in viewer mode records what it would do.
    let _guard = crate::creds::folder_lock();
    let cfg = std::env::temp_dir().join(format!("docket-viewer-{}", std::process::id()));
    unsafe { std::env::set_var("DOCKET_CONFIG_DIR", &cfg) };
    let mut store = crate::scheduler::Store::default();
    let q: Vec<(String, String)> = xv("candidates.queue").as_array().unwrap().iter().map(|p| (p[0].as_str().unwrap().into(), p[1].as_str().unwrap().into())).collect();
    let names = q.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", ");
    let id = store.upsert(None, &paper, "tac", 4, 5, Some(7), q.clone()).unwrap();
    // The preview of "Run automatic invitations now" says what would be sent, and sends nothing.
    let before = seen.lock().unwrap().len();
    let (lines, any) = crate::scheduler::preview(&mut s, &store);
    let tally = format!("{} accepted, 0 awaiting an answer", xn("paper.accepted"));
    assert!(any && lines == [format!("{}: invite {names} ({tally})", paper.number)], "{lines:?}");
    for x in &seen.lock().unwrap()[before..] {
        let b = String::from_utf8_lossy(&x.body);
        assert!(!b.contains("Command=Send") && !b.contains("Command=CancelReview") && !b.contains("Command=Next"), "preview sent {b}");
    }
    let report = crate::scheduler::run(&mut s, &mut store, Some(id));
    let sch = &store.schedules[0];
    assert!(report[0].contains(&format!("{tally}, {} declined", xn("paper.lost"))), "{report:?}");
    assert!(sch.log.iter().any(|l| l.text == format!("Viewer mode — would invite {names}")));
    assert!(sch.queue.iter().all(|b| b.invited_on.is_none()));
    let _ = std::fs::remove_dir_all(cfg);
}

/// PIN database search, adding to the Reviewers list, and the abstract.
#[test]
#[ignore]
fn pins_and_details() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let (base, seen) = serve(dir);
    let mut s = editor(&base, false);
    let paper = the_paper(&mut s);

    let (abs, kws) = s.load_abstract(&paper).unwrap();
    assert!(abs.starts_with(&x("paper.abstract_start")));
    assert_eq!(kws, xs("paper.keywords"));

    let query = x("pin_search.query");
    let (found, more) = s.search_pins("Keywords", &query, 5).unwrap();
    assert_eq!((found.len(), more), (xn("pin_search.found"), Some(xn("pin_search.total") as u32)));
    assert_eq!(found.iter().filter(|c| c.available && !c.in_list).count(), xn("pin_search.addable"), "addable");
    assert!(found.iter().any(|c| crate::model::title_group(&c.title) == "prof"), "the Title column was not read");
    let c = found.iter().find(|c| c.pin == x("pin_search.person.pin")).unwrap();
    assert_eq!((c.name.clone(), c.affiliation.clone(), c.in_list), (x("pin_search.person.name"), x("pin_search.person.affiliation"), false));
    {
        let log = seen.lock().unwrap();
        let search = log.iter().find(|x| x.path.ends_with("/pins.pl") && String::from_utf8_lossy(&x.body).contains("Command=Search")).unwrap();
        let b = String::from_utf8_lossy(&search.body);
        for part in ["SearchIn=Keywords", &format!("SearchFor={query}"), "IncludeKeywords=ON", "PageviewRows=200", "AddReviewers=ON", "Hash=6f41087d0afca1353a9d00cea227535b"] {
            assert!(b.contains(part), "{part} missing: {b}");
        }
    }

    // One person can be added on the saved results page; another is already on the list.
    let add = x("pin_search.add.pin");
    assert_eq!(s.add_to_list(&add).unwrap(), format!("{} was added to your Reviewers list", x("pin_search.add.name")));
    {
        let log = seen.lock().unwrap();
        let sent = log.iter().rev().find(|x| String::from_utf8_lossy(&x.body).contains("SubmitAddToReviewersList")).unwrap();
        let b = String::from_utf8_lossy(&sent.body);
        assert!(b.contains(&format!("AddToReviewers{add}=HIT")) && b.contains("SubmitAddToReviewersList=Add+to+list"), "{b}");
        assert!(!b.contains("Command="), "the Add to list button is a real submit button: {b}");
        assert_eq!(b.matches("=HIT").count(), 1, "only the chosen person is ticked");
    }
    assert!(s.add_to_list(&x("pin_search.already_listed")).unwrap().contains("already on your Reviewers list"));

    // Viewer mode: searching works, adding is refused before anything is sent.
    let mut v = editor(&base, true);
    assert_eq!(v.search_pins("Keywords", &query, 1).unwrap().0.len(), xn("pin_search.found"));
    let n = seen.lock().unwrap().len();
    assert!(format!("{:#}", v.add_to_list(&add).unwrap_err()).contains("viewer mode"));
    assert_eq!(seen.lock().unwrap().len(), n);
}

/// The request built from the complete Request a Review page, as next() submits it.
#[test]
#[ignore]
fn request_form() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let bytes = std::fs::read(format!("{dir}/Request a Review - List complete.html")).unwrap();
    let html = encoding_rs::WINDOWS_1252.decode(&bytes).0.into_owned();
    let page = crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/reviews.pl", html);
    // Two people, as the page names them (one with letters outside windows-1252).
    let people: Vec<(String, String)> = xv("request.people").as_array().unwrap().iter().map(|p| (p[0].as_str().unwrap().into(), p[1].as_str().unwrap().into())).collect();
    let pins: Vec<String> = people.iter().map(|(p, _)| p.clone()).collect();
    let form = crate::papercept::prepare_request_form(&page, &pins).unwrap();
    let entries = form.entries(Some("Next"));
    let text = |n: &str| entries.iter().filter(|e| e.name == n).filter_map(|e| match &e.value { crate::page::EntryValue::Text(t) => Some(t.clone()), _ => None }).collect::<Vec<_>>();
    for (pin, label) in &people {
        assert_eq!(text(&format!("Include{pin}")), [label.clone()]);
    }
    assert_eq!(text("RequestList"), [people.iter().map(|(_, l)| format!("{l}\r\n")).collect::<String>()]);
    assert_eq!(text("Command"), ["Next"]);
    assert_eq!(text("Submission_ID"), [x("request.submission")]);
    assert_eq!(text("Hash"), ["c7512e457e75f88ec5a9c1a1530b7239"]);
    assert_eq!(entries.iter().filter(|e| e.name.starts_with("Include")).count(), 2);
    assert!(crate::papercept::prepare_request_form(&page, &["999999999".into()]).is_err());
    assert!(!crate::http::viewer_allows(&form, Some("Next")), "viewer mode never moves on to sending");
}

/// The page after Next, filled in and sent as send() does.
#[test]
#[ignore]
fn send_form() {
    use crate::model::InviteOptions;
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let bytes = std::fs::read(format!("{dir}/Request a Review - Reviewer selected and soon to be invited.html")).unwrap();
    let html = encoding_rs::WINDOWS_1252.decode(&bytes).0.into_owned();
    let page = crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/requestreview.pl", html);
    let (submission, pin) = (x("request.submission"), x("request.selected_pin"));
    let pins = [pin.clone()];
    let text = |entries: &[crate::page::Entry], n: &str| {
        entries.iter().filter(|e| e.name == n).filter_map(|e| match &e.value { crate::page::EntryValue::Text(t) => Some(t.clone()), _ => None }).collect::<Vec<_>>()
    };

    // Site defaults: deadline December 8, 2026, no attachment, no copy.
    let form = crate::papercept::prepare_send_form(&page, &submission, &pins, &InviteOptions::default()).unwrap();
    let e = form.entries(Some("Send"));
    assert_eq!(text(&e, "Command"), ["Send"]);
    assert_eq!(text(&e, &format!("Include{pin}")), ["ON"]);
    assert_eq!(text(&e, "ReviewerPINs"), [pin.clone()]);
    assert_eq!((text(&e, "MonthDue"), text(&e, "DayDue"), text(&e, "YearDue")), (vec!["12".to_string()], vec!["8".to_string()], vec!["2026".to_string()]));
    assert_eq!(text(&e, "Form_letter"), ["Request a review"]);
    assert!(text(&e, "Cover_message")[0].starts_with("Dear %YOUR_TITLE% %YOUR_GIVEN_NAME% %YOUR_SURNAME%,"));
    assert_eq!(text(&e, "Hash"), ["b16c2db1b6243f45c23a28885e560965"]);
    assert!(text(&e, "AttachSubmission").is_empty() && text(&e, "SendCopy").is_empty());
    for button in ["Back", "Reviews", "Send"] {
        assert!(text(&e, button).is_empty(), "{button} is not clicked");
    }

    // Chosen deadline and attachment.
    let opts = InviteOptions { deadline: chrono::NaiveDate::from_ymd_opt(2027, 1, 15), attach: true, copy: false };
    let e = crate::papercept::prepare_send_form(&page, &submission, &pins, &opts).unwrap().entries(Some("Send"));
    assert_eq!((text(&e, "MonthDue"), text(&e, "DayDue"), text(&e, "YearDue")), (vec!["1".to_string()], vec!["15".to_string()], vec!["2027".to_string()]));
    assert_eq!(text(&e, "AttachSubmission"), ["ON"]);

    // Anything unexpected stops before sending: someone else, another paper, a deadline too far.
    assert!(crate::papercept::prepare_send_form(&page, &submission, &[pin.clone(), "1".into()], &InviteOptions::default()).is_err());
    assert!(crate::papercept::prepare_send_form(&page, &x("paper.id"), &pins, &InviteOptions::default()).is_err());
    let bad = InviteOptions { deadline: chrono::NaiveDate::from_ymd_opt(2030, 1, 1), ..Default::default() };
    assert!(crate::papercept::prepare_send_form(&page, &submission, &pins, &bad).is_err());
    assert!(!crate::http::viewer_allows(&form, Some("Send")), "viewer mode never sends");
}

/// Replay server for manual interface checks:
///   DOCKET_CAPTURES=... cargo test replay_server -- --ignored --nocapture
/// then run a debug build with DOCKET_PORTAL=<printed URL>.
#[test]
#[ignore]
fn replay_server() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let (base, _seen) = serve(dir);
    println!("DOCKET_PORTAL={base}/conferences/scripts/");
    let secs = std::env::var("DOCKET_REPLAY_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    std::thread::sleep(std::time::Duration::from_secs(secs));
}

/// IFAC (ifac-sms.org) and controls.papercept.net pages read like PaperPlaza's.
#[test]
#[ignore]
fn other_sites() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let load = |f: &str, url: &str| {
        let bytes = std::fs::read(format!("{dir}/{f}")).unwrap();
        crate::page::Page::parse(url, encoding_rs::WINDOWS_1252.decode(&bytes).0.into_owned())
    };
    let access = load("IFAC - Access page.html", "https://ifac-sms.org/conferences/scripts/login.pl");
    let js = crate::papercept::parse_journals(&access);
    assert_eq!(js.iter().map(|j| j.code.as_str()).collect::<Vec<_>>(), ["automatica"]);
    assert!(js[0].url.starts_with(&format!("https://ifac-sms.org/journals/automatica/scripts/login.pl?PIN={}", x("ifac.pin"))), "{}", js[0].url);

    let journal = load("IFAC - Automatica Access Page.html", "https://ifac-sms.org/journals/automatica/scripts/login.pl");
    assert!(journal.commands().iter().any(|(_, c)| c == "AccessReviewerspace"));

    let ws = load("IFAC - Reviewer's Workspace - 2.html", "https://ifac-sms.org/journals/automatica/scripts/reviewerspace.pl");
    let a = crate::papercept::parse_assignments(&ws, "automatica");
    assert_eq!(a.len(), xn("ifac.items"));
    let r = a.iter().find(|r| r.review_id == x("ifac.review.id")).unwrap();
    assert_eq!(
        (r.number.clone(), r.recommendation.clone(), r.requested_by.clone(), r.requester_email.clone()),
        (x("ifac.review.number"), x("ifac.review.recommendation"), x("ifac.review.requested_by"), x("ifac.review.requester_email"))
    );

    let pc = load("Papercept - Access page.html", "https://controls.papercept.net/conferences/scripts/login.pl");
    let js = crate::papercept::parse_journals(&pc);
    assert_eq!(js.iter().map(|j| j.code.as_str()).collect::<Vec<_>>(), ["uam", "joe"]);
    assert!(js.iter().all(|j| j.url.starts_with("https://controls.papercept.net/journals/")));
}

/// Reading a submitted review (editor) and the reviews of a paper (reviewer),
/// both allowed in viewer mode.
#[test]
#[ignore]
fn read_reviews() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let (base, _seen) = serve(dir);
    let mut s = editor(&base, true);
    let paper = the_paper(&mut s);
    let reviews = s.load_reviews(&paper).unwrap();
    let r = reviews.iter().find(|r| r.review_id == x("paper.received_review.id")).unwrap();
    let t = s.review_text(r).unwrap();
    assert_eq!(t.reviewer, x("paper.received_review.reviewer"));
    let q = |name: &str| t.answers.iter().find(|a| a.question == name).map(|a| a.answer.clone()).unwrap_or_default();
    assert_eq!(q("Overall recommendation"), x("paper.received_review.recommendation"));
    assert_eq!(q("Confidential comments to the Editorial Staff"), x("paper.received_review.confidential"));
    assert!(q("Comments to the author").starts_with(&x("paper.received_review.comments_start")));
    assert!(t.answers.iter().all(|a| !a.answer.is_empty()), "empty answers are left out");
    let canceled = reviews.iter().find(|r| r.review_id == x("paper.canceled_review.id")).unwrap();
    assert!(s.review_text(canceled).is_err(), "a canceled review has no text");

    s.enter_role("AccessReviewerspace").unwrap();
    let mine = x("reviewer.submitted.id");
    let i = s.inspect_reviews(&mine).unwrap();
    assert_eq!((i.number.clone(), i.current_version.clone(), i.current_status.clone()), (x("reviewer.submitted.number"), x("reviewer.submitted.version"), x("reviewer.submitted.status")));
    assert_eq!(i.versions.len(), 1);
    let v = &i.versions[0];
    let rec = x("reviewer.submitted.recommendation");
    assert_eq!(v.reviews.iter().map(|r| (r.review_id.clone(), r.mine, r.recommendation.clone())).collect::<Vec<_>>(), [(mine, true, rec.clone()), (x("reviewer.submitted.other_review"), false, rec)]);
    assert_eq!(v.reviews[1].comments, x("reviewer.submitted.other_comments"));
    assert_eq!(v.decisions, [x("reviewer.submitted.decision")]);
}

#[test]
#[ignore]
fn files() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let att = std::fs::read(format!("{dir}/Review Details - Attachment.html")).unwrap();
    let page = crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/reviews.pl", encoding_rs::WINDOWS_1252.decode(&att).0.into_owned());
    let t = crate::papercept::parse_review_text(&page).unwrap();
    assert_eq!(t.attachments.len(), 1);
    let a = &t.attachments[0];
    assert_eq!((a.label.as_str(), a.about.as_str()), ("Attachment to the Comments to the Author", "Pdf file, 573 KB"));
    assert!(a.command.starts_with("Download_Review") && a.command.ends_with("__pdf"), "{}", a.command);
    assert!(t.answers.iter().all(|x| !x.question.starts_with("Attachment")), "the attachment is not an answer");
    assert!(t.answers.iter().any(|x| x.question == "Comments to the author" && x.answer == "See the attachment."));

    let (base, seen) = serve(dir);
    // Downloading is allowed in viewer mode.
    let mut s = editor(&base, true);
    let papers = s.load_papers(false).unwrap();
    let paper = papers.iter().find(|p| p.id == x("paper.id")).unwrap();
    assert_eq!(paper.download_cmd, x("files.manuscript_cmd"));
    let other = papers.iter().find(|p| p.id == x("files.version2.id")).unwrap();
    assert_eq!(other.download_cmd, x("files.version2.cmd"));
    let d = s.manuscript(paper).unwrap();
    assert!(d.bytes.starts_with(b"%PDF") && d.mime == "application/pdf");
    assert!(seen.lock().unwrap().iter().any(|y| String::from_utf8_lossy(&y.body).contains(&format!("Command={}", x("files.manuscript_cmd")))));
    // The site answering with a page instead of the file is reported.
    let no_file = papers.iter().find(|p| p.id == x("files.page_instead")).unwrap();
    let e = s.manuscript(no_file).unwrap_err().to_string();
    assert!(e.contains("instead of the file"), "{e}");

    let reviews = s.load_reviews(paper).unwrap();
    let r = reviews.iter().find(|r| r.review_id == x("paper.received_review.id")).unwrap();
    assert!(s.review_attachment(r, &format!("Download_Review{}__pdf", r.review_id)).is_err(), "that review has no attachment link");

    // Reviewer: the submission popup (this one lists no files).
    s.enter_role("AccessReviewerspace").unwrap();
    let mine = s.load_assignments(true).unwrap();
    let cmd = x("files.reviewer_details_cmd");
    assert_eq!(mine.iter().find(|a| a.number.starts_with(&x("files.reviewer_paper"))).map(|a| a.details_cmd.clone()), Some(cmd.clone()));
    assert_eq!(s.submission_files(&cmd).unwrap().len(), 0);
}

/// Reviews of an earlier submission, listed under "Previous Submission …".
#[test]
#[ignore]
fn previous_submission() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let bytes = std::fs::read(format!("{dir}/Manage Reviews - Versions.html")).unwrap();
    let page = crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/reviews.pl", encoding_rs::WINDOWS_1252.decode(&bytes).0.into_owned());
    let rs = crate::papercept::parse_reviews(&page, &x("versions.paper"), "", &x("versions.reviews_cmd"));
    assert_eq!(rs.len(), xn("versions.count"));
    let own: Vec<String> = rs.iter().filter(|r| r.of_version("1")).map(|r| r.review_id.clone()).collect();
    assert_eq!(own, xs("versions.own"));
    let previous = x("versions.previous");
    assert!(rs[own.len()..].iter().all(|r| r.from_submission == previous && r.version == "1"));
}

/// A message to the paper's senior editor through its Contact page.
#[test]
#[ignore]
fn contact_staff() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let (base, seen) = serve(dir);
    let mut s = editor(&base, false);
    let paper = the_paper(&mut s);

    let (handlers, subject) = s.staff_contacts(&paper).unwrap();
    assert_eq!(subject, format!("IEEE-TAC {}", paper.id));
    assert_eq!(handlers.len(), 2);
    let se = &handlers[0];
    assert!(se.role == "Senior Editor" && se.pin.chars().all(|c| c.is_ascii_digit()) && !se.pin.is_empty(), "{se:?}");
    assert!(se.address.starts_with(&format!("{} <", se.name)) && se.address.ends_with(&format!("<{}>", se.email)), "{se:?}");
    assert_eq!(handlers[1].role, "Associate Editor");

    let opts = ContactOptions { do_not_archive: false, my_eyes_only: false, do_not_copy_me: true };
    assert!(s.contact_staff(&paper, &["someone@else.org".into()], "", "", "Hello", &opts, None).is_err(), "only listed handlers");
    let before = seen.lock().unwrap().len();
    let subject = format!("IEEE-TAC {}: question", paper.id);
    let sent = s.contact_staff(&paper, std::slice::from_ref(&se.address), &subject, "", "Dear colleague,\n\nA question.", &opts, None).unwrap();
    assert!(sent.starts_with("Sent to ") && sent.contains("(Senior Editor)"), "{sent}");
    let log = seen.lock().unwrap();
    let sends: Vec<_> = log[before..].iter().filter(|x| multipart_value(&String::from_utf8_lossy(&x.body), "Command").as_deref() == Some("SendMessage")).collect();
    assert_eq!(sends.len(), 1, "one message sent");
    let post = sends[0];
    assert!(post.path.ends_with("/contact.pl"));
    let body = String::from_utf8_lossy(&post.body);
    assert!(post.content_type.starts_with("multipart/form-data"));
    for (name, value) in [("Command", "SendMessage"), ("Subject", subject.as_str()), ("Submission_ID", paper.id.as_str()), ("DoNotCopyMe", "ON")] {
        assert_eq!(multipart_value(&body, name).as_deref(), Some(value), "{name}");
    }
    assert_eq!(multipart_value(&body, "To").as_deref(), Some(se.address.as_str()));
    assert!(multipart_value(&body, "MyEyesOnly").is_none());
}

#[test]
#[ignore]
fn past_reviewers() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/Request a Review.html")).unwrap()).0.into_owned();
    let page = crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/requestreview.pl", html);
    let past = crate::papercept::past_reviewers_in(&page.doc());
    assert_eq!(past.len(), xn("request_page.past.count"));
    assert!(past.iter().all(|p| p.from_submission == x("request_page.past.from") && p.available && !p.review_id.is_empty() && !p.name.is_empty()));
    assert_eq!(past.iter().filter(|p| p.state == "Received").count(), xn("request_page.past.received"));
    let p = past.iter().find(|p| p.pin == x("request_page.past.pin")).unwrap();
    assert_eq!(p.recommendation, x("request_page.past.recommendation"));
    // Their boxes come before the Reviewers list's: inviting uses them.
    let form = page.form().unwrap();
    assert!(past.iter().all(|p| form.get(&format!("Include{}", p.pin)).is_some_and(|c| !c.disabled)));
}

#[test]
#[ignore]
fn paper_log() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/Log report.html")).unwrap()).0.into_owned();
    let page = crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/log.pl", html);
    assert_eq!(page.hidden("Submission_ID"), Some(x("log.paper")));
    let log = crate::papercept::parse_log(&page);
    let all: Vec<&crate::model::Sent> = log.values().flatten().collect();
    assert_eq!(all.iter().filter(|s| s.kind == "confirm").count(), xn("log.confirm"));
    assert_eq!(all.iter().filter(|s| s.kind == "message").count(), xn("log.messages"));
    // A row whose shown time is left empty (same second as the row above) still has its date.
    let c = &log[&x("log.confirm_id")];
    assert_eq!((c.len(), c[0].kind, c[0].date.to_string()), (1, "confirm", x("log.confirm_date")));
    // A confirmation request, then a message: oldest first, with the subject.
    let both = &log[&x("log.both_id")];
    assert_eq!(both.iter().map(|s| s.kind).collect::<Vec<_>>(), ["confirm", "message"]);
    assert_eq!(both[1].subject, x("log.subject"));
    assert!(all.iter().all(|s| (s.kind == "confirm") == s.subject.is_empty()));
}

#[test]
#[ignore]
fn site_notes() {
    use crate::notes::{Kind, Notes, Repeat, Rule, ThanksSettings};
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let _guard = crate::creds::folder_lock();
    let read = |file: &str, script: &str| {
        let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{file}")).unwrap()).0.into_owned();
        crate::page::Page::parse(&format!("https://css.paperplaza.net/journals/tac/scripts/{script}"), html)
    };
    // The site's three lists.
    let id = x("thanks.review_id");
    let accept_box = format!("ThankYouForAccepting{id}");
    let list = crate::papercept::parse_unthanked(&read("Send Thank You Notes.html", "sendthankyounotes.pl"));
    assert_eq!(list.len(), xn("thanks.rows"));
    let u = list.iter().find(|u| u.review_id == id).unwrap();
    assert_eq!((u.state.as_str(), u.paper.clone(), u.reviewer.clone()), ("Confirmed", x("thanks.paper"), x("thanks.reviewer")));
    assert_eq!((u.accept_box.clone(), u.review_box.clone()), (Some(accept_box.clone()), None));
    let rem = crate::papercept::parse_site_list(&read("Send Review Reminders.html", "sendreminders.pl"));
    assert_eq!(rem.len(), xn("site_lists.reminders.rows"));
    let early = rem.iter().find(|i| i.review_id == x("site_lists.reminders.early_id")).unwrap();
    assert_eq!(early.days, Some(xv("site_lists.reminders.early_days").as_i64().unwrap()), "negative days are read (written with a minus sign)");
    assert!(early.due.is_some() && early.previous.is_empty());
    let twice = rem.iter().find(|i| i.review_id == x("site_lists.reminders.twice_id")).unwrap();
    assert_eq!((twice.days, twice.previous.len()), (Some(xv("site_lists.reminders.twice_days").as_i64().unwrap()), 2));
    assert!(twice.previous[0] < twice.previous[1] && rem.iter().all(|i| i.checkbox.starts_with("Include") && !i.paper.is_empty() && !i.reviewer.is_empty()));
    let conf = crate::papercept::parse_site_list(&read("Request Review Confirmations.html", "requestconfirmations.pl"));
    assert_eq!(conf.len(), xn("site_lists.confirmations.rows"));
    assert_eq!((conf[0].review_id.clone(), conf[0].days), (x("site_lists.confirmations.first_id"), Some(xv("site_lists.confirmations.first_days").as_i64().unwrap())));

    let (base, seen) = serve(dir.clone());
    let long_ago = chrono::NaiveDate::from_ymd_opt(2000, 1, 1).unwrap();
    let on = |r: bool| Rule { on: r, since: None };
    let fresh = |accept: bool, confirm: bool, remind: bool, ask: bool| {
        let mut n = Notes::default();
        let rep = |on: bool, max: u32| Repeat { on, after_days: 7, max, ask, copy_me: true, attach: true, letter: String::new() };
        n.set(ThanksSettings { accept: on(accept), review: on(false), copy_me: false, ask, ..Default::default() }, rep(confirm, 2), rep(remind, 3), Some((crate::papercept::SITES[0].0, "tac", "IEEE-TAC", true)), long_ago);
        n
    };
    let sends = |cmd: &str| {
        let want = format!("Command={cmd}");
        seen.lock().unwrap().iter().filter(|q| String::from_utf8_lossy(&q.body).split('&').any(|kv| kv == want)).map(|q| (q.path.clone(), String::from_utf8_lossy(&q.body).into_owned())).collect::<Vec<_>>()
    };
    let checked = |body: &str, prefix: &str| body.split('&').filter(|kv| kv.starts_with(prefix)).map(String::from).collect::<Vec<_>>();

    // Viewer mode reads the lists but sends and records nothing.
    let mut n = fresh(true, true, true, false);
    let report = crate::notes::run(&mut editor(&base, true), &mut n, None);
    assert!(report.iter().any(|l| l.contains("viewer mode — would send a thank-you note")), "{report:#?}");
    assert!(report.iter().any(|l| l.contains("viewer mode — would send a review reminder")), "{report:#?}");
    assert!(sends("SendThankYouNotes").is_empty() && sends("SendReminders").is_empty() && n.done.is_empty());

    // Ask me first: everything due is held, nothing sent.
    let mut s = editor(&base, false);
    let mut n = fresh(true, true, true, true);
    crate::notes::run(&mut s, &mut n, None);
    assert!(sends("SendThankYouNotes").is_empty() && sends("SendReminders").is_empty() && n.done.is_empty());
    let kinds = |n: &Notes, k: Kind| n.pending.iter().filter(|p| p.kind == k).count();
    let (held_r, held_c) = (kinds(&n, Kind::Remind), kinds(&n, Kind::Confirm));
    assert!(kinds(&n, Kind::Accept) == 1 && held_r > 0 && held_c > 0, "{:#?}", n.pending);
    assert!(!n.pending.iter().any(|p| p.review_id == x("site_lists.reminders.early_id") && p.kind == Kind::Remind), "not overdue");
    assert!(n.pending.iter().any(|p| p.review_id == x("site_lists.reminders.twice_id") && p.kind == Kind::Remind), "reminded twice, at most 3");
    // Approving one reminder sends only that one, with the site's options; the others stay held.
    let one = n.pending.iter().find(|p| p.kind == Kind::Remind).unwrap().clone();
    crate::notes::run(&mut s, &mut n, Some(&[one.key.clone()]));
    let sent = sends("SendReminders");
    assert_eq!(sent.len(), 1);
    let (path, body) = &sent[0];
    assert!(path.ends_with("/journals/tac/scripts/sendreminders.pl"), "{path}");
    let boxes = checked(body, "Include");
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    assert!(boxes[0].ends_with(&format!("={}", one.review_id)));
    assert!(body.split('&').any(|kv| kv == "SendCopies=ON") && body.split('&').any(|kv| kv == "AttachSubmission=ON") && !body.split('&').any(|kv| kv.starts_with("CheckAll=")));
    assert!(body.contains("Cover_message=Dear+%25YOUR_TITLE%25"), "the site's letter, unchanged");
    assert_eq!(n.done.len(), 1);
    assert!(n.done[0].outcome.starts_with("not confirmed"), "the saved list does not change after sending: {}", n.done[0].outcome);
    assert_eq!((kinds(&n, Kind::Remind), kinds(&n, Kind::Confirm)), (held_r - 1, held_c));
    assert!(crate::activity::load().iter().any(|e| e.kind == "reminder" && e.paper == one.paper));

    // Sent right away: thank-you note and confirmation requests (at most 2, the site's earlier ones count).
    let mut n = fresh(true, true, false, false);
    let report = crate::notes::run(&mut s, &mut n, None);
    let thanks = sends("SendThankYouNotes");
    assert_eq!(thanks.len(), 1, "{report:#?}");
    assert_eq!(checked(&thanks[0].1, "ThankYouFor"), [format!("{accept_box}=ON")]);
    assert!(thanks[0].1.contains("Cover_message_1=Dear+%25YOUR_TITLE%25"));
    let conf_sent = sends("SendReminders");
    assert_eq!(conf_sent.len(), 2);
    assert!(conf_sent[1].0.ends_with("/requestconfirmations.pl"));
    let due_conf = conf.iter().filter(|i| i.days.unwrap() >= 7 && i.previous.len() < 2 && i.previous.last().is_none_or(|d| (chrono::Local::now().date_naive() - *d).num_days() >= 7)).count();
    assert_eq!(checked(&conf_sent[1].1, "Include").len(), due_conf);
    assert!(n.pending.is_empty());
    // Checked again: nothing is sent twice.
    let again = crate::notes::run(&mut s, &mut n, None);
    assert_eq!((sends("SendThankYouNotes").len(), sends("SendReminders").len()), (1, 2), "{again:#?}");

    // By hand, with one of the templates as the letter: the reviewer's name
    // becomes the site's placeholders, the rest is filled in.
    let tpl = |name: &str, body: &str| crate::templates::Template { name: name.into(), subject: String::new(), body: body.into() };
    crate::templates::Templates { signature: "J. Smith".into(), list: vec![tpl("Thanks", "Dear %reviewerfirstname,\n\nthank you.\n%signature"), tpl("Late", "Dear %reviewername, review %reviewid is late.")] }
        .save()
        .unwrap();
    let (rows, letter) = crate::notes::offered(&mut s, Kind::Accept).unwrap();
    assert!(rows.iter().any(|d| d.review_id == id) && letter.starts_with("Dear %YOUR_TITLE% %YOUR_GIVEN_NAME%"));
    let report = crate::notes::send_by_hand(&mut s, Kind::Accept, &[id.clone(), "999999999".into()], Some("Dear %reviewerfirstname,\n\nthank you.\n%signature".into()), true, false).unwrap();
    assert!(report.iter().any(|l| l.contains("999999999") && l.contains("not on PaperPlaza's list")), "{report:#?}");
    let thanks = sends("SendThankYouNotes");
    assert_eq!(thanks.len(), 2);
    let body = &thanks[1].1;
    assert_eq!(checked(body, "ThankYouFor"), [format!("{accept_box}=ON")]);
    assert!(body.contains("Cover_message_1=Dear+%25YOUR_GIVEN_NAME%25%2C") && body.contains("thank+you.") && body.contains("J.+Smith"), "{body}");
    assert!(body.split('&').any(|kv| kv == "SendCopies=ON"));
    // A letter with values of the review: each review is sent on its own, filled
    // from its paper's Manage Reviews page (the replay has two papers' pages).
    let (rows, _) = crate::notes::offered(&mut s, Kind::Remind).unwrap();
    assert_eq!(rows.len(), rem.len());
    let mut known: Vec<crate::model::Review> = Vec::new();
    for p in s.load_papers(false).unwrap() {
        known.extend(s.load_reviews(&p).unwrap_or_default());
    }
    let ids: Vec<String> = rows.iter().filter(|d| known.iter().any(|r| r.review_id == d.review_id)).take(2).map(|d| d.review_id.clone()).collect();
    assert!(!ids.is_empty(), "a reminder row of a replayed paper");
    let before = sends("SendReminders").len();
    let letter = "Dear %reviewername, review %reviewid of “%title” is late.";
    let report = crate::notes::send_by_hand(&mut s, Kind::Remind, &ids, Some(letter.into()), false, false).unwrap();
    let sent = sends("SendReminders");
    assert_eq!(sent.len(), before + ids.len(), "{report:#?}");
    // The form is sent in the site's encoding (Windows-1252).
    let field = |body: &str, name: &str| {
        let v = body.split('&').find_map(|kv| kv.strip_prefix(&format!("{name}="))).unwrap_or_default().replace('+', " ");
        let bytes: Vec<u8> = percent_encoding::percent_decode_str(&v).collect();
        encoding_rs::WINDOWS_1252.decode(&bytes).0.into_owned()
    };
    for (q, rid) in sent[before..].iter().zip(&ids) {
        let r = known.iter().find(|r| &r.review_id == rid).unwrap();
        assert_eq!(checked(&q.1, "Include").len(), 1);
        let want = format!("Dear %YOUR_GIVEN_NAME% %YOUR_SURNAME%, review {rid} of “{}” is late.", r.paper_title);
        assert_eq!(field(&q.1, "Cover_message"), want);
        assert!(!q.1.split('&').any(|kv| kv == "SendCopies=ON" || kv == "AttachSubmission=ON"));
    }
    // A review whose paper's page cannot be read is reported, not sent with an unfilled letter.
    let other: Vec<String> = rows.iter().filter(|d| !known.iter().any(|r| r.review_id == d.review_id)).take(1).map(|d| d.review_id.clone()).collect();
    if !other.is_empty() {
        let report = crate::notes::send_by_hand(&mut s, Kind::Remind, &other, Some(letter.into()), false, false).unwrap();
        assert!(report.iter().any(|l| l.contains("not sent") && l.contains("reading the review for the letter")), "{report:#?}");
        assert_eq!(sends("SendReminders").len(), before + ids.len());
    }
}

/// The workspace's settings kept by the site ("Show tagged submissions only",
/// a search, another page) are reset before the papers are read.
#[test]
#[ignore]
fn workspace_settings_are_reset() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let tmp = std::env::temp_dir().join(format!("docket-sticky-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    for e in std::fs::read_dir(&dir).unwrap().flatten() {
        if e.file_name() != "Workspace.html" {
            #[cfg(unix)]
            std::os::unix::fs::symlink(e.path(), tmp.join(e.file_name())).unwrap();
            #[cfg(not(unix))]
            if e.path().is_file() {
                std::fs::copy(e.path(), tmp.join(e.file_name())).unwrap();
            }
        }
    }
    let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/Workspace.html")).unwrap()).0.into_owned();
    let sticky = html
        .replace(r#"name="ShowTaggedOnly" value="ON""#, r#"name="ShowTaggedOnly" value="ON" checked"#)
        .replace(r#"name="SearchFor" value="""#, r#"name="SearchFor" value="Doe""#)
        .replace(r#"name="Page" value="1""#, r#"name="Page" value="2""#);
    assert!(sticky.contains("ShowTaggedOnly\" value=\"ON\" checked") && sticky.contains("value=\"Doe\"") && sticky.contains("name=\"Page\" value=\"2\""));
    std::fs::write(tmp.join("Workspace.html"), encoding_rs::WINDOWS_1252.encode(&sticky).0).unwrap();
    let (base, seen) = serve(tmp.to_string_lossy().into_owned());
    let mut s = editor(&base, false);
    let papers = s.load_papers(false).unwrap();
    assert_eq!(papers.len(), xn("papers"));
    let resets: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|q| q.path.ends_with("/workspace.pl"))
        .map(|q| String::from_utf8_lossy(&q.body).into_owned())
        .filter(|b| !b.split('&').any(|kv| kv.starts_with("Command=")))
        .collect();
    assert_eq!(resets.len(), 1, "one submit resets the settings");
    let kv: Vec<&str> = resets[0].split('&').collect();
    assert!(kv.contains(&"SearchFor=") && kv.contains(&"Page=1"), "{}", resets[0]);
    assert!(!kv.iter().any(|x| x.starts_with("ShowTaggedOnly=") || x.starts_with("ShowAll=")), "{}", resets[0]);
    let _ = std::fs::remove_dir_all(&tmp);
}

/// A mark the site may put after a reviewer's PIN ("Doe, Jane (12345)§") is
/// not part of the name, and the PIN is still read.
#[test]
#[ignore]
fn marks_after_the_pin() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/Manage Reviews.html")).unwrap()).0.into_owned();
    let url = "https://css.paperplaza.net/journals/tac/scripts/workspace.pl";
    let (id, cmd) = (x("paper.id"), x("paper.reviews_cmd"));
    let plain = crate::papercept::parse_reviews(&crate::page::Page::parse(url, html.clone()), &id, "", &cmd);
    assert!(!plain.is_empty() && plain.iter().all(|r| !r.pin.is_empty()));
    let mut marked = html;
    for r in &plain {
        marked = marked.replace(&format!("({})", r.pin), &format!("({})§", r.pin));
    }
    let again = crate::papercept::parse_reviews(&crate::page::Page::parse(url, marked), &id, "", &cmd);
    assert_eq!(again.len(), plain.len());
    for (a, b) in again.iter().zip(&plain) {
        assert_eq!((&a.reviewer, &a.pin, &a.first_name, &a.last_name), (&b.reviewer, &b.pin, &b.first_name, &b.last_name));
        assert!(!a.reviewer.contains('§') && !a.first_name.contains('('));
    }
}


#[test]
#[ignore]
fn decision_save() {
    use crate::model::DecisionDraft;
    use crate::papercept::DecisionSave;
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let (base, seen) = serve(dir);
    let mut s = editor(&base, false);
    let paper = the_paper(&mut s);
    let d = s.load_decision(&paper).unwrap();
    assert_eq!(d.current, xv("decision.v1.current").as_u64().unwrap() as u32);
    let draft = DecisionDraft { decision: d.decision.clone(), report: Some(d.report.clone()), cover: d.cover.clone(), overwrite: true, ..Default::default() };
    // Overwriting the current draft with what it holds: confirmed on the page read again.
    let before = seen.lock().unwrap().len();
    match s.save_decision(&paper, &draft, false).unwrap() {
        DecisionSave::Saved(m, _) => assert!(m.starts_with(&format!("Saved as draft {}", d.current)), "{m}"),
        DecisionSave::Confirm(q) => panic!("asked {q}"),
    }
    let sent = seen.lock().unwrap()[before..].to_vec();
    let cmd_of = |x: &Seen| multipart_value(&String::from_utf8_lossy(&x.body), "Command").unwrap_or_default();
    let save = sent.iter().find(|x| cmd_of(x) == format!("SaveAsDraft{}", d.current)).expect("the save was sent");
    let body = String::from_utf8_lossy(&save.body).to_string();
    assert!(save.content_type.starts_with("multipart"));
    assert_eq!(multipart_value(&body, "Publication_decision").as_deref(), Some(d.decision.as_str()));
    assert!(multipart_value(&body, &format!("MailTo{}", x("decision.v1.se_pin"))).is_none(), "no one is notified without notify");
    assert!(!sent.iter().any(|x| x.path.ends_with("decision_aja.pl")), "overwriting has no version check");
    assert!(!sent.iter().any(|x| cmd_of(x) == "SubmitDecision"), "never executed");
    // A new draft: version check first, then the page read again does not show it.
    let before = seen.lock().unwrap().len();
    let err = s.save_decision(&paper, &DecisionDraft { overwrite: false, ..draft.clone() }, false).unwrap_err();
    assert!(format!("{err:#}").contains("did not confirm"), "{err:#}");
    let sent = seen.lock().unwrap()[before..].to_vec();
    let check = sent.iter().find(|x| x.path.ends_with("decision_aja.pl")).expect("version checked");
    assert!(String::from_utf8_lossy(&check.body).contains(&format!("checkVersion={}", xv("decision.v1.new"))));
    // Notify: the senior editor ticked, the others not.
    let before = seen.lock().unwrap().len();
    let notify = DecisionDraft { notify: true, mail_to: vec![x("decision.v1.se_pin")], ..draft.clone() };
    assert!(matches!(s.save_decision(&paper, &notify, false).unwrap(), DecisionSave::Saved(m, _) if m.contains("e-mailed")));
    let sent = seen.lock().unwrap()[before..].to_vec();
    let body = sent.iter().find(|x| cmd_of(x).starts_with("SaveAndSendAs")).map(|x| String::from_utf8_lossy(&x.body).to_string()).unwrap();
    assert_eq!(multipart_value(&body, &format!("MailTo{}", x("decision.v1.se_pin"))).as_deref(), Some("ON"));
    assert_eq!(body.matches("name=\"MailTo").count(), 1);
    // Unknown decision or no recipient: refused before anything is sent.
    assert!(s.save_decision(&paper, &DecisionDraft { decision: "Accept everything".into(), ..draft.clone() }, false).is_err());
    assert!(s.save_decision(&paper, &DecisionDraft { notify: true, mail_to: vec![], ..draft.clone() }, false).is_err());
    // Viewer mode: refused.
    let mut v = editor(&base, true);
    let paper = the_paper(&mut v);
    assert!(v.load_decision(&paper).is_ok(), "the page can be read in viewer mode");
    assert!(v.save_decision(&paper, &draft, false).is_err());
}

#[test]
#[ignore]
fn decision_pages() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let read = |v: u32| {
        let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/Publication Decision_v{v}.html")).unwrap()).0.into_owned();
        crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/decision.pl", html)
    };
    let n = |k: &str| xv(k).as_u64().unwrap() as u32;
    // A draft saved, a report required.
    let p1 = read(1);
    let d = crate::papercept::parse_decision(&p1);
    assert_eq!((d.current, d.has_report, d.report_required), (n("decision.v1.current"), true, true));
    assert!(d.status.starts_with("Draft ") && !d.report.is_empty() && !d.cover.is_empty());
    assert!(d.decision.ends_with(&x("decision.v1.code")) && d.decisions.contains(&d.decision));
    assert_eq!((d.decisions.len(), d.letters.len(), d.drafts.len()), (xn("decision.v1.decisions"), xn("decision.v1.letters"), xn("decision.v1.drafts")));
    assert_eq!(d.corresponding, x("paper.authors.corresponding"));
    assert_eq!(d.handlers.len(), 2);
    assert!(d.handlers.iter().any(|h| h.pin == x("decision.v1.se_pin") && h.label.ends_with("Senior Editor") && h.checked));
    assert_eq!((d.new_draft, d.notify_draft), (Some(n("decision.v1.new")), Some(n("decision.v1.notify"))));
    // A new draft goes through the site's version check; "save and send" over the current one does not.
    let (url, body) = crate::papercept::version_check_pub(&p1, &format!("SaveAsDraft{}", d.new_draft.unwrap())).unwrap();
    assert!(url.ends_with("/decision_aja.pl") && body.contains(&format!("checkVersion={}", d.new_draft.unwrap())) && body.contains("Submission_ID="));
    assert!(crate::papercept::version_check_pub(&p1, &format!("SaveAndSendAs{}", d.current)).is_none());
    // No report, a yes/no question, several drafts with a confidential note.
    let d = crate::papercept::parse_decision(&read(2));
    assert_eq!((d.current, d.has_report), (n("decision.v2.current"), false));
    assert_eq!(d.questions.iter().map(|q| (q.index, q.text.clone(), q.checked)).collect::<Vec<_>>(), [(1, x("decision.v2.question"), false)]);
    assert_eq!((d.decisions.len(), d.drafts.len()), (xn("decision.v2.decisions"), xn("decision.v2.drafts")));
    assert!(d.drafts.iter().all(|e| (e.number == n("decision.v2.noted_draft")) != e.note.is_empty() && e.when.ends_with("Time") && !e.by.is_empty()));
    assert_eq!((d.new_draft, d.notify_draft), (Some(n("decision.v2.new")), Some(n("decision.v2.notify"))));
    // No draft yet: both links check the version.
    let p4 = read(4);
    let d = crate::papercept::parse_decision(&p4);
    assert_eq!((d.current, d.status.as_str(), d.report_required, d.decision.as_str()), (0, "No draft decision found", true, ""));
    assert_eq!((d.new_draft, d.notify_draft), (Some(n("decision.v4.new")), Some(n("decision.v4.notify"))));
    assert!(crate::papercept::version_check_pub(&p4, "SaveAndSendAs1").is_some());
}

#[test]
fn archive_pages() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let read = |f: &str| {
        let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{f}")).unwrap()).0.into_owned();
        crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/archive.pl", html)
    };
    let list = crate::papercept::parse_archive_list(&read("Archive Items.html"));
    assert_eq!(list.len(), xn("archive.count"));
    for (k, n) in xv("archive.kinds").as_object().unwrap() {
        assert_eq!(list.iter().filter(|i| i.kind == k).count() as u64, n.as_u64().unwrap(), "{k}");
    }
    let f = &list[0];
    assert_eq!((f.id.clone(), f.stamp.clone(), f.version.clone(), f.user.clone()),
               (x("archive.first.id"), x("archive.first.stamp"), x("archive.first.version"), x("archive.first.user")));
    // The list page shows no details window.
    assert!(crate::papercept::parse_archive_item(&read("Archive Items.html"), &f.id).is_none());
    let item = |what: &str| crate::papercept::parse_archive_item(&read(&x(&format!("archive.{what}_file"))), &x(&format!("archive.{what}_id"))).unwrap();
    let field = |fs: &[(String, String)], l: &str| fs.iter().find(|(k, _)| k == l).map(|(_, v)| v.clone()).unwrap_or_default();
    let d = item("decision");
    assert_eq!(field(&d, "Publication decision"), x("archive.decision"));
    assert!(field(&d, "Cover message").starts_with(&x("archive.letter_start")));
    assert!(!d.iter().any(|(k, _)| k == "Description" || k == "Version"), "fields already in the list are left out");
    assert_eq!(field(&item("se"), "Confidential note for Editorial staff use only"), x("archive.se_note"));
    assert_eq!(field(&item("ae"), "Confidential note for Editorial staff use only"), x("archive.ae_note"));
    assert_eq!(field(&item("email"), "Subject"), x("archive.email_subject"));
    assert!(field(&item("message"), "Message").starts_with(&x("archive.message_start")));
    // Another item's window is not taken for this one.
    assert!(crate::papercept::parse_archive_item(&read(&x("archive.decision_file")), &x("archive.se_id")).is_none());
}

#[test]
#[ignore]
fn archive_replay() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let (base, seen) = serve(dir);
    // In viewer mode: opening the archive and its items is only reading.
    let mut s = editor(&base, true);
    let paper = the_paper(&mut s);
    let before = seen.lock().unwrap().len();
    let items = s.load_archive(&paper.id, Some(&paper)).unwrap();
    assert_eq!(items.len(), xn("archive.count"));
    let read: Vec<_> = items.iter().filter(|i| i.error.is_empty()).collect();
    assert_eq!(items.len() - read.len(), xn("archive.uncaptured"), "items whose page was not saved fail alone");
    let d = items.iter().find(|i| i.id == x("archive.decision_id")).unwrap();
    assert!(d.fields.iter().any(|(k, v)| k == "Publication decision" && *v == x("archive.decision")));
    let sent = seen.lock().unwrap()[before..].to_vec();
    let cmds: Vec<String> = sent
        .iter()
        .filter_map(|q| {
            let t = String::from_utf8_lossy(&q.body).to_string();
            t.split('&').find_map(|kv| kv.strip_prefix("Command=")).map(str::to_string).or_else(|| multipart_value(&t, "Command"))
        })
        .collect();
    assert!(cmds.iter().any(|c| c == "Archive"));
    assert!(cmds.iter().all(|c| !c.starts_with("Update") && !c.starts_with("Delete") && c != "AddItem"), "{cmds:?}");
}

#[test]
#[ignore]
fn earlier_submission() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    // "Previous submission ID" on a details page: empty on the saved ones.
    let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{}", x("goto.file"))).unwrap()).0.into_owned();
    let page = crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/update.pl", html.clone());
    assert_eq!(page.hidden("Submission_ID"), Some(x("goto.id")));
    assert_eq!(crate::papercept::previous_submission_id(&page), None);
    let filled = regex::Regex::new(r"(Previous submission ID</td>\s*<td>)&nbsp;").unwrap().replace(&html, "${1}24-0001&nbsp;").to_string();
    let page = crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/update.pl", filled);
    assert_eq!(crate::papercept::previous_submission_id(&page).as_deref(), Some("24-0001"));
    // A submission not in the list: opened with "Go to", then its archive, in viewer mode.
    let (base, seen) = serve(dir);
    let mut s = editor(&base, true);
    let paper = the_paper(&mut s);
    assert_eq!(s.previous_submissions(&paper).unwrap(), Vec::<String>::new());
    let before = seen.lock().unwrap().len();
    let items = s.load_archive(&x("goto.id"), None).unwrap();
    assert_eq!(items.len(), xn("archive.count"));
    let sent = seen.lock().unwrap()[before..].to_vec();
    let go = sent.iter().find(|q| multipart_value(&String::from_utf8_lossy(&q.body), "Command").as_deref() == Some("GoTo")
        || String::from_utf8_lossy(&q.body).contains("Command=GoTo")).expect("Go to was used");
    assert!(String::from_utf8_lossy(&go.body).contains(&x("goto.id")));
}

#[test]
fn files_page() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let read = |f: &str, script: &str| {
        let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{f}")).unwrap()).0.into_owned();
        crate::page::Page::parse(&format!("https://css.paperplaza.net/journals/tac/scripts/{script}"), html)
    };
    let page = read(&x("files_page.file"), "files.pl");
    assert_eq!(page.hidden("Submission_ID"), Some(x("files_page.id")));
    let files = crate::papercept::parse_files(&page);
    assert_eq!(files.len(), xn("files_page.count"));
    let kinds: Vec<String> = files.iter().map(|f| f.kind.clone()).collect();
    assert_eq!(&serde_json::json!(kinds), xv("files_page.kinds"));
    let versions: Vec<String> = files.iter().map(|f| f.version.clone()).collect();
    assert_eq!(&serde_json::json!(versions), xv("files_page.versions"));
    let r = files.iter().find(|f| f.command == x("files_page.response_cmd")).unwrap();
    assert_eq!((r.size.as_str(), r.extension.as_str()), (x("files_page.response_size").as_str(), "pdf"));
    assert!(files.iter().all(|f| f.command.starts_with("Download") && !f.when.is_empty()));
    // Another page has no files table.
    assert!(crate::papercept::parse_files(&read("Archive Items.html", "archive.pl")).is_empty());
    // The archive of the revised paper: every item listed, also the one whose time stamp has no date.
    assert_eq!(crate::papercept::parse_archive_list(&read(&x("archive_v2.file"), "archive.pl")).len(), xn("archive_v2.count"));
}

#[test]
#[ignore]
fn files_replay() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let (base, seen) = serve(dir);
    // In viewer mode: the Files page and its downloads are only reading.
    let mut s = editor(&base, true);
    let id = x("files_page.id");
    let paper = s.load_papers(false).unwrap().into_iter().find(|p| p.id == id).unwrap();
    let before = seen.lock().unwrap().len();
    let files = s.paper_files(&id, Some(&paper)).unwrap();
    assert_eq!(files.len(), xn("files_page.count"));
    let d = s.paper_file(&id, Some(&paper), &x("files_page.response_cmd")).unwrap();
    assert!(d.bytes.starts_with(b"%PDF"));
    assert!(s.paper_file(&id, Some(&paper), "UploadNewFile").is_err(), "only downloads");
    assert!(s.paper_file(&id, Some(&paper), "Download999999_01_MS__pdf").is_err(), "only the files listed");
    let sent = seen.lock().unwrap()[before..].to_vec();
    let cmds: Vec<String> = sent
        .iter()
        .filter_map(|q| {
            let t = String::from_utf8_lossy(&q.body).to_string();
            t.split('&').find_map(|kv| kv.strip_prefix("Command=")).map(str::to_string).or_else(|| multipart_value(&t, "Command"))
        })
        .collect();
    assert!(cmds.contains(&"Files".to_string()) && cmds.contains(&x("files_page.response_cmd")), "{cmds:?}");
    assert!(cmds.iter().all(|c| c != "UploadNewFile"), "{cmds:?}");
}

#[test]
fn conference_pages() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let read = |f: &str, url: &str| {
        let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{f}")).unwrap()).0.into_owned();
        crate::page::Page::parse(url, html)
    };
    let access = read("Access page.html", "https://css.paperplaza.net/conferences/scripts/login.pl");
    let confs = crate::papercept::parse_conferences(&access);
    assert_eq!(confs.len(), xn("conferences.count"));
    assert_eq!((confs[0].name.as_str(), confs[0].command.as_str()), (x("conferences.first_name").as_str(), x("conferences.first_command").as_str()));
    assert!(confs.iter().all(|c| c.about.starts_with("Reviewer of submission")), "{confs:?}");
    // Journal access pages have no conference "Enter".
    assert!(crate::papercept::parse_conferences(&read("IEEE-TAC Access Page.html", "https://css.paperplaza.net/journals/tac/scripts/login.pl")).is_empty());
    let page = read(&x("conferences.file"), "https://css.paperplaza.net/conferences/scripts/revspace.pl");
    assert_eq!(page.hidden("ConfID"), Some(x("conferences.conf_id")));
    let rows = crate::papercept::parse_conference_assignments(&page, "conf:1", "Some conference");
    assert_eq!(rows.len(), xn("conferences.rows"));
    assert_eq!(rows.iter().filter(|a| a.state == "Canceled" && a.state_date.is_some()).count(), xn("conferences.canceled"));
    assert!(rows.iter().all(|a| !a.number.is_empty() && !a.title.is_empty() && !a.requested_by.is_empty() && a.venue == "Some conference"));
}

#[test]
fn review_pages() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let read = |f: &str, script: &str| {
        let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{f}")).unwrap()).0.into_owned();
        crate::page::Page::parse(&format!("https://css.paperplaza.net/journals/tac/scripts/{script}"), html)
    };
    let page = read(&x("review_form.file"), "reviewform.pl");
    let form = crate::papercept::parse_review_form(&page).unwrap();
    assert_eq!(form.review_id, x("review_form.review_id"));
    assert!(form.number.starts_with(&x("review_form.number_start")) && !form.title.is_empty());
    assert_eq!(form.fields.len(), xn("review_form.fields"));
    for (kind, key) in [("radio", "radio"), ("checkbox", "checkbox"), ("textarea", "textarea"), ("file", "file_fields")] {
        assert_eq!(form.fields.iter().filter(|f| f.kind == kind).count(), xn(&format!("review_form.{key}")), "{kind}");
    }
    assert_eq!(form.fields.iter().filter(|f| f.required.is_some()).count(), xn("review_form.required"));
    assert!(form.fields.iter().all(|f| !f.label.is_empty() && !f.section.is_empty() && f.value.is_empty()), "every question has its text; nothing filled yet");
    let field = |n: &str| form.fields.iter().find(|f| f.name == x(n)).unwrap();
    let rec = field("review_form.rec_name");
    assert_eq!(rec.options.len(), xn("review_form.rec_options"));
    assert!(rec.options.iter().all(|o| !o.label.is_empty()));
    assert_eq!(field("review_form.confidential").max_len, Some(xn("review_form.confidential_max")));
    assert_eq!(field("review_form.author").max_len, Some(xn("review_form.author_max")));
    assert!(form.can_save && form.can_submit && form.copy_box.is_some());
    assert_eq!(page.form().unwrap().field_list(), x("review_form.field_list"), "as the page's getfieldlist() builds it");
    // Other pages are not review forms.
    assert!(crate::papercept::parse_review_form(&read(&x("invitation.file"), "confirmreview.pl")).is_none());

    let inv = crate::papercept::parse_invitation(&read(&x("invitation.file"), "confirmreview.pl"));
    assert_eq!((inv.review_id.as_str(), inv.number.as_str(), inv.deadline.as_str(), inv.kind.as_str(), inv.manuscript_cmd.as_str()),
               (x("invitation.review_id").as_str(), x("invitation.number").as_str(), x("invitation.deadline").as_str(), x("invitation.kind").as_str(), x("invitation.manuscript").as_str()));
    assert!(!inv.title.is_empty() && !inv.requested_by.is_empty());
    assert!(inv.keywords.len() > "Keywords".len() && inv.abstract_text.len() > 100, "the texts under the headings, not the headings");
    // The workspace rows: an invitation, then the same review once accepted.
    let rid = x("invitation.review_id");
    let pending = crate::papercept::parse_assignments(&read(&x("invitation.pending"), "reviewerspace.pl"), "tac");
    let a = pending.iter().find(|a| a.review_id == rid).unwrap();
    assert!(a.state.starts_with("Requested") && a.other_actions.contains(&format!("Confirm{rid}")) && a.other_actions.contains(&format!("Review{rid}")));
    let open = crate::papercept::parse_assignments(&read(&x("invitation.open"), "reviewerspace.pl"), "tac");
    let a = open.iter().find(|a| a.review_id == rid).unwrap();
    assert!(a.state.starts_with("Confirmed") && !a.other_actions.contains(&format!("Confirm{rid}")) && a.other_actions.contains(&format!("Review{rid}")));

    // Another journal's form (Automatica, on ifac-sms.org): drop-down questions, a choice already made.
    let read_aut = |f: &str, script: &str| {
        let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{f}")).unwrap()).0.into_owned();
        crate::page::Page::parse(&format!("https://ifac-sms.org/journals/automatica/scripts/{script}"), html)
    };
    let page = read_aut(&x("other_form.file"), "reviewform.pl");
    let form = crate::papercept::parse_review_form(&page).unwrap();
    assert_eq!(form.review_id, x("other_form.review_id"));
    assert_eq!(form.fields.len(), xn("other_form.fields"));
    for (kind, key) in [("select", "select"), ("radio", "radio"), ("textarea", "textarea"), ("file", "file_fields")] {
        assert_eq!(form.fields.iter().filter(|f| f.kind == kind).count(), xn(&format!("other_form.{key}")), "{kind}");
    }
    assert_eq!(form.fields.iter().filter(|f| f.required.is_some()).count(), xn("other_form.required"), "drop-downs are checked too");
    assert!(form.fields.iter().filter(|f| f.kind == "select").all(|f| f.options.first().is_some_and(|o| o.value.is_empty()) && f.value.is_empty()));
    assert!(form.fields.iter().all(|f| !f.label.is_empty() && !f.section.is_empty()));
    assert_eq!(form.fields.iter().filter(|f| !f.value.is_empty()).count(), 1, "the paper type is chosen already");
    assert!(form.can_save && form.can_submit && form.copy_box.is_some());
    assert_eq!(page.form().unwrap().field_list(), x("other_form.field_list"));
    let inv = crate::papercept::parse_invitation(&read_aut(&x("other_invitation.file"), "confirmreview.pl"));
    assert_eq!((inv.review_id.as_str(), inv.number.as_str(), inv.deadline.as_str(), inv.kind.as_str(), inv.manuscript_cmd.as_str()),
               (x("other_invitation.review_id").as_str(), x("other_invitation.number").as_str(), x("other_invitation.deadline").as_str(), x("other_invitation.kind").as_str(), x("other_invitation.manuscript").as_str()));
    assert!(inv.keywords.len() > "Keywords".len() && inv.abstract_text.len() > 100);
    let after = crate::papercept::parse_assignments(&read_aut(&x("other_invitation.after"), "reviewerspace.pl"), "automatica");
    let a = after.iter().find(|a| a.review_id == inv.review_id).unwrap();
    assert!(a.state.starts_with("Confirmed") && a.other_actions.contains(&format!("Review{}", inv.review_id)));
}

#[test]
#[ignore]
fn review_replay() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let (base, seen) = serve(dir.clone());
    let rid = x("invitation.review_id");
    let pending = || {
        // As the replay serves its pages: every address on the replay server.
        let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{}", x("invitation.pending"))).unwrap()).0.into_owned();
        let html = html.replace("https://css.paperplaza.net", &base).replace("http://css.paperplaza.net", &base);
        crate::page::Page::parse(&format!("{base}/journals/tac/scripts/reviewerspace.pl"), html)
    };
    let mut values = std::collections::BTreeMap::new();
    values.insert(x("review_form.rec_name"), x("review_form.rec_value"));
    values.insert(x("review_form.followup"), "No".to_string());
    values.insert(x("review_form.confidential"), "Fine.".to_string());
    values.insert(x("review_form.author"), "Line one.\nLine two.".to_string());
    // Viewer mode: the form and the invitation can be read; nothing is saved, submitted or answered.
    let mut v = editor(&base, true);
    v.enter_reviewer("tac").unwrap();
    v.set_page_for_test(pending());
    assert_eq!(v.review_form(&rid).unwrap().fields.len(), xn("review_form.fields"));
    v.set_page_for_test(pending());
    assert_eq!(v.invitation(&rid).unwrap().number, x("invitation.number"));
    let before = seen.lock().unwrap().len();
    v.set_page_for_test(pending());
    assert!(format!("{:#}", v.save_review(&rid, &values, None, false, false).unwrap_err()).contains("viewer mode"));
    v.set_page_for_test(pending());
    assert!(format!("{:#}", v.answer_invitation(&rid, true, "", false).unwrap_err()).contains("viewer mode"));
    let posted = |from: usize| seen.lock().unwrap()[from..].iter().map(|q| String::from_utf8_lossy(&q.body).to_string()).collect::<Vec<_>>();
    assert!(posted(before).iter().all(|b| !b.contains("Decision") && !b.contains("FieldList")), "nothing was sent");

    let mut s = editor(&base, false);
    s.enter_reviewer("tac").unwrap();
    // Save: the values, the field list and the Save button; the check afterwards fails
    // here (the replay does not keep anything), and says so.
    let before = seen.lock().unwrap().len();
    s.set_page_for_test(pending());
    let err = s.save_review(&rid, &values, Some(("review.pdf", b"%PDF-1.4")), true, false).unwrap_err();
    let sent = posted(before);
    let save = sent.iter().find(|b| b.contains("name=\"FieldList\"")).expect("the form was sent");
    for want in [x("review_form.rec_value"), "Fine.".to_string(), "Line one.\r\nLine two.".to_string(), x("review_form.field_list"), "name=\"Save\"".to_string(), "filename=\"review.pdf\"".to_string(), "name=\"CopyToReviewer\"".to_string()] {
        assert!(save.contains(&want), "{want} missing");
    }
    assert_ne!(multipart_value(save, "Command").as_deref(), Some("Submit"), "Save does not submit");
    assert!(!format!("{err:#}").contains("viewer mode"), "{err:#}");
    // Submit: refused while a required answer is missing; with all, sent with Command=Submit.
    s.set_page_for_test(pending());
    let mut partial = values.clone();
    partial.remove(&x("review_form.author"));
    partial.insert(x("review_form.author"), String::new());
    assert!(s.save_review(&rid, &partial, None, false, true).is_err());
    assert!(posted(before + sent.len()).iter().all(|b| multipart_value(b, "Command").as_deref() != Some("Submit")), "nothing submitted");
    let before = seen.lock().unwrap().len();
    s.set_page_for_test(pending());
    let err = s.save_review(&rid, &values, None, false, true).unwrap_err();
    let sent = posted(before);
    assert!(sent.iter().any(|b| multipart_value(b, "Command").as_deref() == Some("Submit") && b.contains("Fine.")), "submitted");
    assert!(format!("{err:#}").contains("still shows") || format!("{err:#}").contains("check"), "the workspace did not change, so it is reported: {err:#}");
    // Too long a text is refused before anything is sent.
    let mut long = values.clone();
    long.insert(x("review_form.confidential"), "x".repeat(xn("review_form.confidential_max") + 1));
    s.set_page_for_test(pending());
    let before = seen.lock().unwrap().len();
    assert!(format!("{:#}", s.save_review(&rid, &long, None, false, false).unwrap_err()).contains("at most"));
    assert!(posted(before).iter().all(|b| !b.contains("FieldList")));
    // Accept: the choice and the note are sent; the workspace check then reports the outcome.
    let before = seen.lock().unwrap().len();
    s.set_page_for_test(pending());
    let _ = s.answer_invitation(&rid, true, "Happy to help.", false);
    let sent = posted(before);
    assert!(sent.iter().any(|b| b.contains("Decision=Accept") && b.contains("Cover_note=Happy+to+help.") && b.contains("Command=Submit")), "{sent:?}");
}

#[test]
#[ignore]
fn tag_pages() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{}", x("tags.file"))).unwrap()).0.into_owned();
    let page = crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/workspace.pl", html);
    let papers = crate::papercept::parse_workspace(&page);
    let tags: Vec<&crate::model::Tag> = papers.iter().flat_map(|p| &p.tags).collect();
    assert_eq!(tags.len(), xn("tags.count"));
    assert!(tags.iter().all(|t| !t.id.is_empty() && t.id.chars().all(|c| c.is_ascii_digit()) && !t.label.is_empty() && !t.name.is_empty() && !t.background.is_empty()));
    // A paper awaiting the decision ("Decision" instead of "Reviews") is listed too.
    let d = papers.iter().find(|p| p.id == x("tags.decision_paper")).expect("the paper awaiting a decision");
    assert!(d.reviews_cmd.starts_with("Decision") && !d.tags.is_empty(), "{d:?}");
    let p = papers.iter().find(|p| p.id == x("tags.paper")).unwrap();
    assert!(p.tags.iter().any(|t| t.id == x("tags.id") && t.label == x("tags.label")));
    // Where the tags are saved: the page's own script.
    let (url, token, pin, uid) = crate::papercept::tag_context_in(&page).unwrap();
    assert!(url.ends_with("/journals/tac/scripts/tags_aja.pl") && !token.is_empty() && uid.chars().all(|c| c.is_ascii_digit()));
    assert_eq!(pin, x("tags.pin"));
    assert_eq!(Some(token), page.hidden("Token"), "the session token of the page");
    // The box the site shows for that tag (saved open on the page).
    let d = crate::papercept::parse_tag_box(&page, &x("tags.id"));
    assert_eq!(d.label, x("tags.label"));
    assert!(d.private && d.memo.is_empty() && d.lines.len() >= 4, "{d:?}");
}

#[test]
#[ignore]
fn paper_log_events() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/Log report.html")).unwrap()).0.into_owned();
    let page = crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/log.pl", html);
    let ev = crate::papercept::parse_log_events(&page);
    for kind in ["submitted", "assigned", "requested", "accepted", "declined", "confirm", "message", "canceled", "status"] {
        assert_eq!(ev.iter().filter(|e| e.kind == kind).count(), xn(&format!("log.events.{kind}")), "{kind}");
    }
    assert!(ev.windows(2).all(|w| w[0].date <= w[1].date), "oldest first");
    assert_eq!(ev[0].kind, "submitted");
    // Every answer is matched to the request before it, of the same reviewer.
    for (i, e) in ev.iter().enumerate().filter(|(_, e)| e.kind == "accepted" || e.kind == "declined") {
        assert!(ev[..i].iter().any(|r| r.kind == "requested" && r.review_id == e.review_id && r.pin == e.pin && r.date <= e.date), "{e:?}");
    }
}

/// The Logs of a paper decided and forwarded to the publisher, and of a paper
/// with two versions: decisions, status changes, versions, reviews received.
#[test]
#[ignore]
fn paper_log_decisions_and_versions() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    for which in ["decided", "revised"] {
        let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{}", x(&format!("log.{which}.file")))).unwrap()).0.into_owned();
        let page = crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/log.pl", html);
        let ev = crate::papercept::parse_log_events(&page);
        for kind in ["requested", "accepted", "declined", "confirm", "reminder", "received", "canceled", "status", "decision", "version", "final"] {
            assert_eq!(ev.iter().filter(|e| e.kind == kind).count(), xn(&format!("log.{which}.{kind}")), "{which}: {kind}");
        }
        assert!(ev.windows(2).all(|w| w[0].date <= w[1].date), "oldest first");
        let decisions: Vec<&str> = ev.iter().filter(|e| e.kind == "decision").map(|e| e.text.as_str()).collect();
        let want = xs(&format!("log.{which}.decisions"));
        assert_eq!(decisions.len(), want.len());
        assert!(decisions.iter().zip(&want).all(|(d, w)| d.starts_with(w.as_str())), "{which}: {decisions:?}");
        // Each review received names a review that was requested.
        for e in ev.iter().filter(|e| e.kind == "received") {
            assert!(ev.iter().any(|r| r.kind == "requested" && r.review_id == e.review_id && r.pin == e.pin), "{which}: {e:?}");
        }
        // A new version comes after the decision on the one before.
        for v in ev.iter().filter(|e| e.kind == "version" && e.text != "1") {
            assert!(ev.iter().any(|d| d.kind == "decision" && d.date <= v.date), "{which}: version {} before any decision", v.text);
        }
    }
    let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{}", x("log.decided.file"))).unwrap()).0.into_owned();
    let ev = crate::papercept::parse_log_events(&crate::page::Page::parse("https://css.paperplaza.net/journals/tac/scripts/log.pl", html));
    assert_eq!(ev.iter().filter(|e| e.kind == "status").last().map(|e| e.text.as_str()), Some("Forwarded to publisher"));
}

/// A conference on another PaperCept site (ECC on controls.papercept.net): its
/// workspace, a request to answer, its review form and its file list.
#[test]
#[ignore]
fn conference_reviewing() {
    let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
    use crate::papercept::{parse_conf_invitation, parse_conf_review_form, parse_conference_assignments, parse_submission_files};
    let read = |f: &str, script: &str, base: &str| {
        let html = encoding_rs::WINDOWS_1252.decode(&std::fs::read(format!("{dir}/{}", x(f))).unwrap()).0.into_owned();
        let html = html.replace("https://controls.papercept.net", base).replace("http://controls.papercept.net", base);
        crate::page::Page::parse(&format!("{base}/conferences/scripts/{script}"), html)
    };
    let site = "https://controls.papercept.net";
    let rid = x("ecc.review_id");
    // The workspace: the request not yet answered, the reviews submitted, a canceled one.
    let rows = parse_conference_assignments(&read("ecc.pending", "revspace.pl", site), "conf:ecc", "ECC");
    assert_eq!(rows.len(), xn("ecc.rows"));
    assert_eq!(rows.iter().filter(|a| a.state == "Submitted").count(), xn("ecc.submitted"));
    assert_eq!(rows.iter().filter(|a| a.state == "Canceled").count(), xn("ecc.canceled"));
    let req = rows.iter().find(|a| a.review_id == rid).unwrap();
    assert_eq!((req.state.as_str(), req.number.as_str(), req.details_cmd.as_str()), ("Requested", x("ecc.number").as_str(), x("ecc.files_cmd").as_str()));
    assert!(req.due.is_some() && req.state_date.is_none());
    assert!(req.other_actions.contains(&format!("Confirm{rid}")) && req.other_actions.contains(&format!("ReviewPaper{rid}")));
    let after = parse_conference_assignments(&read("ecc.confirmed", "revspace.pl", site), "conf:ecc", "ECC");
    let now = after.iter().find(|a| a.review_id == rid).unwrap();
    assert_eq!(now.state, "Confirmed");
    assert!(now.due.is_some() && !now.other_actions.iter().any(|c| c.starts_with("Confirm")));

    // The request: its paper, the agreement to tick to accept.
    let inv = parse_conf_invitation(&read("ecc.invitation", "confirm.pl", site), &x("ecc.number")).unwrap();
    assert_eq!((inv.review_id.as_str(), inv.number.as_str(), inv.kind.as_str()), (rid.as_str(), x("ecc.number").as_str(), x("ecc.kind").as_str()));
    assert!(!inv.title.is_empty() && !inv.authors.is_empty() && !inv.deadline.is_empty() && !inv.requested_on.is_empty() && inv.abstract_text.len() > 200);
    assert!(inv.agreement.contains("confidential"), "{}", inv.agreement);
    assert!(parse_conf_invitation(&read("ecc.invitation", "confirm.pl", site), "1").is_none(), "another submission is not on the page");

    // The review form: drop-down menus, the grades, two texts and an attachment.
    let form = parse_conf_review_form(&read("ecc.form", "reviewform.pl", site)).unwrap();
    assert_eq!((form.review_id.as_str(), form.fields.len(), form.can_save, form.can_submit), (rid.as_str(), xn("ecc.fields"), true, true));
    let required: Vec<&str> = form.fields.iter().filter(|f| f.required.is_some()).map(|f| f.name.as_str()).collect();
    assert_eq!(required, xv("ecc.required").as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect::<Vec<_>>());
    let grade = form.fields.iter().find(|f| f.name == "Overall_assessment").unwrap();
    assert_eq!((grade.kind.as_str(), grade.options.len()), ("radio", xn("ecc.grades")));
    assert!(grade.options[0].label.contains(" · "), "grade, assessment and action: {}", grade.options[0].label);
    let confidence = form.fields.iter().find(|f| f.name == "Confidence").unwrap();
    assert_eq!((confidence.kind.as_str(), confidence.options[0].value.as_str()), ("select", ""), "an empty first choice");
    assert!(!confidence.help.is_empty());
    assert_eq!(form.fields.iter().find(|f| f.name == "Confidential_comments").unwrap().max_len, Some(xn("ecc.confidential_max")));
    let file = form.fields.iter().find(|f| f.kind == "file").unwrap();
    assert_eq!((file.label.as_str(), file.required.is_none()), ("Attachment", true));

    // The file list.
    let files = parse_submission_files(&read("ecc.files", "reviewerfiles.pl", site)).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].command, x("ecc.ms_cmd"));
    assert!(files[0].label.starts_with("First submission") && files[0].about.contains("bytes"), "{:?}", files[0]);

    // Acting on it, through the replay (a login on IEEE CSS whose conference is
    // shown the ECC pages).
    let (base, seen) = serve(dir.clone());
    let conf = format!("conf:{}", x("conferences.conf_id"));
    let open = |viewer: bool| {
        let mut s = Session::new(None, viewer).unwrap().with_portal(&format!("{base}/conferences/scripts/"));
        s.login("someone@example.org", "x").unwrap();
        s.enter_reviewer(&conf).unwrap();
        s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
        s
    };
    let posted = |from: usize| seen.lock().unwrap()[from..].iter().map(|q| String::from_utf8_lossy(&q.body).to_string()).collect::<Vec<_>>();
    let mut s = open(false);
    assert_eq!(s.invitation(&rid).unwrap().number, x("ecc.number"));
    s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    let pdf = s.invitation_manuscript(&rid).unwrap();
    assert!(pdf.bytes.starts_with(b"%PDF"));
    s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    assert_eq!(s.review_form(&rid).unwrap().fields.len(), xn("ecc.fields"));

    // Viewer mode: nothing is answered or saved.
    let mut v = open(true);
    let before = seen.lock().unwrap().len();
    assert!(format!("{:#}", v.answer_invitation(&rid, true, "", true).unwrap_err()).contains("viewer mode"));
    v.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    let mut values = std::collections::BTreeMap::new();
    values.insert("Confidence".to_string(), "Confident".to_string());
    values.insert("Overall_assessment".to_string(), "B".to_string());
    values.insert("Confidential_comments".to_string(), "Fine.".to_string());
    values.insert("Comments_for_author".to_string(), "Line one.\nLine two.".to_string());
    assert!(format!("{:#}", v.save_review(&rid, &values, None, false, false).unwrap_err()).contains("viewer mode"));
    assert!(posted(before).iter().all(|b| !b.contains("Decision") && !b.contains("Fine.")), "nothing was sent");

    // Accepting needs the agreement; then the choice, the note and the agreement are sent for this submission only.
    let number = x("ecc.number");
    let before = seen.lock().unwrap().len();
    s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    assert!(format!("{:#}", s.answer_invitation(&rid, true, "Glad to.", false).unwrap_err()).contains("confidentiality"));
    assert!(posted(before).iter().all(|b| !b.contains("Decision")), "nothing sent without the agreement");
    s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    let _ = s.answer_invitation(&rid, true, "Glad to.", true);
    let sent = posted(before);
    let answer = sent.iter().find(|b| b.contains(&format!("Decision{number}="))).expect("the answer was sent");
    let pairs = |b: &str| b.split('&').map(str::to_string).collect::<Vec<_>>();
    for want in [format!("Decision{number}=Accept"), format!("Cover_note{number}=Glad+to."), "Checkbox1=on".to_string(), "Submit=Submit".to_string()] {
        assert!(pairs(answer).contains(&want), "{want} missing");
    }
    // Declining needs no agreement.
    let before = seen.lock().unwrap().len();
    s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    let _ = s.answer_invitation(&rid, false, "", false);
    let decline = posted(before).into_iter().find(|b| b.contains(&format!("Decision{number}="))).unwrap();
    assert!(pairs(&decline).contains(&format!("Decision{number}=Decline")) && !pairs(&decline).contains(&"Checkbox1=on".to_string()));

    // Save: the values, the time stamp and the Save button; the check afterwards
    // cannot pass here (the replay keeps nothing) and says so.
    let before = seen.lock().unwrap().len();
    s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    let err = s.save_review(&rid, &values, Some(("review.pdf", b"%PDF-1.4")), false, false).unwrap_err();
    let save = posted(before).into_iter().find(|b| b.contains("Fine.")).expect("the form was sent");
    for want in ["Confident", "name=\"Overall_assessment\"", "Line one.\r\nLine two.", "name=\"Save\"", "filename=\"review.pdf\"", "name=\"Javascript_Now\""] {
        assert!(save.contains(want), "{want} missing");
    }
    assert!(!save.contains("name=\"Submit\"") && !save.contains("FieldList"));
    assert!(!format!("{err:#}").contains("viewer mode"), "{err:#}");
    // Submit: refused before sending while a required answer is missing.
    let mut partial = values.clone();
    partial.insert("Comments_for_author".to_string(), String::new());
    let before = seen.lock().unwrap().len();
    s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    assert!(format!("{:#}", s.save_review(&rid, &partial, None, false, true).unwrap_err()).contains("Comments to authors"));
    assert!(posted(before).iter().all(|b| !b.contains("name=\"Submit\"")), "nothing submitted");
    // Too long a text is refused before anything is sent.
    let mut long = values.clone();
    long.insert("Confidential_comments".to_string(), "x".repeat(xn("ecc.confidential_max") + 1));
    s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    assert!(format!("{:#}", s.save_review(&rid, &long, None, false, false).unwrap_err()).contains("at most"));
    // With every answer, Submit is the button clicked.
    let before = seen.lock().unwrap().len();
    s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    let _ = s.save_review(&rid, &values, None, false, true);
    assert!(posted(before).iter().any(|b| b.contains("name=\"Submit\"") && b.contains("Fine.")), "submitted");

    // A submitted review: its "Review" link shows the reviews overview (yours
    // only until the decision is sent).
    let srid = x("ecc.submitted_review");
    assert!(rows.iter().find(|a| a.review_id == srid).unwrap().can_inspect && !req.can_inspect);
    let o = crate::papercept::parse_conf_review_overview(&read("ecc.overview", "reviewersreviewinfo.pl", site), &srid).unwrap();
    assert!(!o.title.is_empty() && !o.authors.is_empty() && !o.number.is_empty());
    let mine: Vec<_> = o.versions[0].reviews.iter().filter(|r| r.mine).collect();
    assert_eq!(mine.len(), 1);
    assert!(!mine[0].recommendation.is_empty() && mine[0].comments.len() > 50 && !mine[0].reviewer_no.is_empty());
    assert_eq!(o.versions[0].decisions, vec!["No decision has been taken on this submission".to_string()]);
    assert!(crate::papercept::parse_conf_review_overview(&read("ecc.overview", "reviewersreviewinfo.pl", site), "1").is_none(), "not that review's page");
    s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    let i = s.inspect_reviews(&srid).unwrap();
    assert_eq!(i.versions[0].reviews.iter().filter(|r| r.mine).count(), 1);
    s.set_page_for_test(read("ecc.pending", "revspace.pl", &base));
    assert!(format!("{:#}", s.inspect_reviews(&rid).unwrap_err()).contains("not submitted"), "an open review has no overview yet");

    // A delegate reviewer (once the review is accepted): the page, a look-up, a
    // PIN checked, saved and removed again.
    let confirmed = || read("ecc.confirmed", "revspace.pl", &base);
    assert_eq!(x("delegate.review_id"), rid);
    s.set_page_for_test(confirmed());
    let d = s.delegate_page(&rid).unwrap();
    assert_eq!((d.review_id.as_str(), d.number.as_str(), d.pin.as_str(), d.history.as_str()), (rid.as_str(), x("ecc.number").as_str(), "", "No delegate reviewer assigned"));
    assert!(d.can_save && !d.can_delete && !d.can_invite && !d.title.is_empty());
    let d = s.delegate_lookup(&rid, &x("delegate.lookup_name")).unwrap();
    assert_eq!(d.results.len(), xn("delegate.results"));
    assert!(d.results.iter().all(|r| r.pin.chars().all(|c| c.is_ascii_digit()) && r.name.contains(' ') && !r.about.is_empty()));
    assert!(s.delegate_lookup(&rid, "x").is_err(), "two letters at least");
    let pin = x("delegate.pin");
    let d = s.delegate_check(&rid, &pin).unwrap();
    assert_eq!(d.checked_pin, pin);
    assert!(d.checked.contains('@') && d.checked.contains(", "), "name, e-mail: {} chars", d.checked.len());
    assert!(s.delegate_check(&rid, "12a").is_err());
    let before = seen.lock().unwrap().len();
    let d = s.delegate_save(&rid, &pin).unwrap();
    assert_eq!((d.pin.as_str(), d.history.as_str()), (pin.as_str(), "Not yet invited"));
    assert!(d.who.contains('@') && d.can_delete && d.can_invite && d.message.contains("successfully saved"), "{}", d.message);
    let sent = posted(before);
    assert!(sent.iter().any(|b| b.contains("Command=CheckPIN") && b.contains(&format!("dPIN={pin}"))), "checked first");
    assert!(sent.iter().any(|b| b.contains("Command=SaveDelegatePIN") && b.contains(&format!("dPIN={pin}"))), "then saved");
    assert!(sent.iter().all(|b| !b.contains("SendInvitation=") && !b.contains("CreatePIN.x=CreatePIN")), "no invitation sent, no PIN created");
    let d = s.delegate_delete(&rid).unwrap();
    assert_eq!((d.pin.as_str(), d.history.as_str()), ("", "No delegate reviewer assigned"));
    assert!(d.message.contains("successfully deleted"));
    // Viewer mode: the page, a look-up and a check, but no saving.
    let mut v = open(true);
    v.set_page_for_test(confirmed());
    assert!(v.delegate_page(&rid).is_ok());
    assert_eq!(v.delegate_lookup(&rid, &x("delegate.lookup_name")).unwrap().results.len(), xn("delegate.results"));
    let before = seen.lock().unwrap().len();
    assert!(format!("{:#}", v.delegate_save(&rid, &pin).unwrap_err()).contains("viewer mode"));
    assert!(posted(before).iter().all(|b| !b.contains("Command=SaveDelegatePIN")), "nothing saved");
}
