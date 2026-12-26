// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Looking people up in the server's directory (Jabber Search, XEP-0055),
//! as one adds a contact. A directory says which fields it can be searched
//! by, and finds those who match all that are filled in, so each field that
//! may hold a name is asked for by itself. A `*` after the term asks for
//! those who start with it, which some take literally, such as ejabberd
//! with its Mnesia database, so where nobody does, the term goes alone.

use std::collections::HashMap;

use anyhow::Result;
use caelum_core::{AccountEvent, Member};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::disco::DiscoInfoResult;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::stanza_error::StanzaError;

use crate::{Session, reason};

const NS_SEARCH: &str = "jabber:iq:search";
/// People listed at most.
const FOUND: usize = 20;
/// The fields that may hold what the user typed: of each group, the first
/// the directory has.
const FIELDS: [&[&str]; 5] = [
    &["user", "username", "login"],
    &["fn", "name"],
    &["nick", "nickname"],
    &["first", "given"],
    &["last", "family"],
];

#[derive(Default)]
pub struct PeopleSession {
    /// The directory found, usually the server's vCard service.
    pub directory: Option<Jid>,
    pub iqs: HashMap<String, PeopleIq>,
    /// How it can be searched, once it said.
    form: Option<Form>,
    /// What to look for once it did.
    waiting: Option<String>,
    /// Counts searches, so answers to an earlier one are dropped.
    generation: u64,
    search: Search,
}

/// The search under way.
#[derive(Default)]
struct Search {
    query: String,
    /// What to ask next should nobody be found: the term alone.
    exact: Vec<Element>,
    /// Answers still to come.
    left: usize,
    found: Vec<Member>,
    error: Option<String>,
}

pub enum PeopleIq {
    /// The fields it can be searched by.
    Form,
    Search(u64),
}

/// How a directory can be searched.
#[derive(Clone, Debug, PartialEq)]
struct Form {
    /// It takes a data form (XEP-0004) rather than plain elements.
    data: bool,
    /// Its fields with their type, which plain elements do not have.
    fields: Vec<(String, Option<String>)>,
}

/// Whether service discovery describes a directory of people.
pub fn is_directory(info: &DiscoInfoResult) -> bool {
    info.features.contains(NS_SEARCH)
        && info
            .identities
            .iter()
            .any(|i| i.category == "directory" && i.type_ == "user")
}

impl Form {
    fn read(query: &Element) -> Self {
        if let Some(form) = query.get_child("x", ns::DATA_FORMS) {
            let fields = form
                .children()
                .filter(|c| c.is("field", ns::DATA_FORMS))
                .filter_map(|f| {
                    Some((f.attr("var")?.to_owned(), f.attr("type").map(str::to_owned)))
                })
                .collect();
            return Self { data: true, fields };
        }
        Self {
            data: false,
            fields: query
                .children()
                .map(|c| (c.name().to_owned(), None))
                .collect(),
        }
    }

    /// The directory's own name for a field, whatever its case.
    fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(var, kind)| {
                var.eq_ignore_ascii_case(name) && kind.as_deref().is_none_or(|k| k != "boolean")
            })
            .map(|(var, _)| var.as_str())
    }

    /// The requests that look for `term`, or what starts with it, in every
    /// field a name may be in.
    fn requests(&self, term: &str, starts: bool) -> Vec<Element> {
        let rest = if starts { "*" } else { "" };
        // One field for all, and which others it goes for (Openfire).
        if self.data
            && let Some(search) = self.field("search")
        {
            let everywhere = self
                .fields
                .iter()
                .filter(|(_, kind)| kind.as_deref() == Some("boolean"))
                .map(|(var, _)| (var.as_str(), "1".to_owned()));
            let fields = std::iter::once((search, format!("{term}{rest}"))).chain(everywhere);
            return vec![self.request(fields.collect())];
        }
        FIELDS
            .iter()
            .filter_map(|names| {
                names
                    .iter()
                    .find_map(|name| Some((*name, self.field(name)?)))
            })
            .map(|(name, var)| {
                // An address starts with the user's name.
                let term = match name {
                    "user" | "username" | "login" => term.split('@').next().unwrap_or(term),
                    _ => term,
                };
                self.request(vec![(var, format!("{term}{rest}"))])
            })
            .collect()
    }

    fn request(&self, fields: Vec<(&str, String)>) -> Element {
        let query = Element::builder("query", NS_SEARCH);
        if !self.data {
            return query
                .append_all(fields.into_iter().filter_map(|(name, value)| {
                    let name = tokio_xmpp::minidom::rxml::NcName::try_from(name).ok()?;
                    Some(Element::builder(name, NS_SEARCH).append(value).build())
                }))
                .build();
        }
        let field = |var: &str, value: &str| {
            Element::builder("field", ns::DATA_FORMS)
                .attr(xml_ncname!("var").into(), var)
                .append(
                    Element::builder("value", ns::DATA_FORMS)
                        .append(value)
                        .build(),
                )
                .build()
        };
        query
            .append(
                Element::builder("x", ns::DATA_FORMS)
                    .attr(xml_ncname!("type").into(), "submit")
                    .append(field("FORM_TYPE", NS_SEARCH))
                    .append_all(fields.iter().map(|(var, value)| field(var, value)))
                    .build(),
            )
            .build()
    }
}

/// The people an answer lists.
fn read_people(query: &Element) -> Vec<Member> {
    let person = |value: &dyn Fn(&str) -> Option<String>| {
        let jid = BareJid::new(&value("jid")?).ok()?;
        jid.node()?;
        let full = || {
            let parts = [value("first"), value("last")];
            let name = parts.into_iter().flatten().collect::<Vec<_>>().join(" ");
            (!name.is_empty()).then_some(name)
        };
        Some(Member {
            name: value("fn")
                .or_else(|| value("nick"))
                .or_else(|| value("name"))
                .or_else(full)
                .unwrap_or_else(|| jid.to_string()),
            id: jid.to_string(),
            ..Default::default()
        })
    };
    let filled = |text: String| Some(text.trim().to_owned()).filter(|t| !t.is_empty());
    if let Some(form) = query.get_child("x", ns::DATA_FORMS) {
        return form
            .children()
            .filter(|c| c.is("item", ns::DATA_FORMS))
            .filter_map(|item| {
                person(&|name| {
                    item.children()
                        .find(|f| f.attr("var").is_some_and(|v| v.eq_ignore_ascii_case(name)))
                        .and_then(|f| f.get_child("value", ns::DATA_FORMS))
                        .and_then(|v| filled(v.text()))
                })
            })
            .collect();
    }
    query
        .children()
        .filter(|c| c.is("item", NS_SEARCH))
        .filter_map(|item| {
            person(&|name| match name {
                "jid" => item.attr("jid").map(str::to_owned),
                _ => item
                    .get_child(name, NS_SEARCH)
                    .and_then(|v| filled(v.text())),
            })
        })
        .collect()
}

impl Session {
    async fn ask_directory(&mut self, payload: Element, set: bool, kind: PeopleIq) -> Result<()> {
        let id = self.next_id("people");
        self.people.iqs.insert(id.clone(), kind);
        let to = self.people.directory.clone();
        let iq = match set {
            true => crate::iq_set(id, to, payload),
            false => crate::iq_get(id, to, payload),
        };
        self.send(iq.into()).await
    }

    /// Answers `SearchUsers` from the server's directory, if it has one.
    pub(crate) async fn search_users(&mut self, query: String) -> Result<()> {
        let term = query.trim().trim_end_matches('*').to_owned();
        if term.is_empty() || self.people.directory.is_none() {
            self.ctx.events.send(AccountEvent::UserMatches {
                query,
                users: Vec::new(),
                error: None,
            });
            return Ok(());
        }
        let Some(form) = self.people.form.clone() else {
            // Of what is typed meanwhile, the last is looked for.
            if self.people.waiting.replace(query).is_none() {
                let query = Element::builder("query", NS_SEARCH).build();
                self.ask_directory(query, false, PeopleIq::Form).await?;
            }
            return Ok(());
        };
        self.people.generation += 1;
        self.people.search = Search {
            query,
            exact: form.requests(&term, false),
            ..Default::default()
        };
        self.look_for(form.requests(&term, true)).await
    }

    async fn look_for(&mut self, requests: Vec<Element>) -> Result<()> {
        let generation = self.people.generation;
        self.people.search.left = requests.len();
        if requests.is_empty() {
            self.found_people();
        }
        for request in requests {
            self.ask_directory(request, true, PeopleIq::Search(generation))
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn on_people_iq(
        &mut self,
        kind: PeopleIq,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        match kind {
            PeopleIq::Form => {
                let waiting = self.people.waiting.take();
                match result {
                    Ok(payload) => {
                        self.people.form = payload.as_ref().map(Form::read);
                        if let Some(query) = waiting
                            && self.people.form.is_some()
                        {
                            self.search_users(query).await?;
                        }
                    }
                    Err(error) => {
                        log::info!("the directory cannot be searched: {}", reason(&error));
                        self.people.directory = None;
                    }
                }
            }
            PeopleIq::Search(generation) if generation == self.people.generation => {
                let own = self.own.to_string();
                let search = &mut self.people.search;
                search.left = search.left.saturating_sub(1);
                match result {
                    Ok(payload) => {
                        for person in payload.iter().flat_map(read_people) {
                            let known = search.found.iter().any(|m| m.id == person.id);
                            if !known && person.id != own && search.found.len() < FOUND {
                                search.found.push(person);
                            }
                        }
                    }
                    Err(error) => search.error = Some(reason(&error)),
                }
                if search.left == 0 {
                    let exact = std::mem::take(&mut search.exact);
                    if search.found.is_empty() && search.error.is_none() {
                        self.look_for(exact).await?;
                    } else {
                        self.found_people();
                    }
                }
            }
            PeopleIq::Search(_) => {}
        }
        Ok(())
    }

    fn found_people(&mut self) {
        let search = std::mem::take(&mut self.people.search);
        let mut users = search.found;
        for user in &mut users {
            user.avatar = BareJid::new(&user.id)
                .ok()
                .and_then(|jid| self.avatar_of(&jid));
        }
        self.ctx.events.send(AccountEvent::UserMatches {
            query: search.query,
            error: search.error.filter(|_| users.is_empty()),
            users,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(xml: &str) -> Element {
        xml.parse().unwrap()
    }

    #[test]
    fn a_form_is_searched_field_by_field() {
        // As ejabberd has it.
        let form = Form::read(&element(
            "<query xmlns='jabber:iq:search'><instructions>x</instructions>\
             <x xmlns='jabber:x:data' type='form'><field type='text-single' var='user'/>\
             <field type='text-single' var='fn'/><field type='text-single' var='nick'/>\
             <field type='text-single' var='email'/></x></query>",
        ));
        let requests = form.requests("ann@example.org", true);
        let asked: Vec<(String, String)> = requests
            .iter()
            .map(|r| {
                let form = r.get_child("x", ns::DATA_FORMS).unwrap();
                let field = form.children().nth(1).unwrap();
                let value = field.children().next().unwrap().text();
                (field.attr("var").unwrap().to_owned(), value)
            })
            .collect();
        let term = "ann@example.org*".to_owned();
        assert_eq!(
            asked,
            [
                ("user".to_owned(), "ann*".to_owned()),
                ("fn".to_owned(), term.clone()),
                ("nick".to_owned(), term)
            ]
        );
    }

    #[test]
    fn a_form_with_one_field_is_searched_everywhere() {
        // As Openfire has it.
        let form = Form::read(&element(
            "<query xmlns='jabber:iq:search'><x xmlns='jabber:x:data' type='form'>\
             <field type='hidden' var='FORM_TYPE'/><field type='text-single' var='search'/>\
             <field type='boolean' var='Username'/><field type='boolean' var='Name'/></x></query>",
        ));
        let requests = form.requests("ann", true);
        let [request] = &requests[..] else {
            panic!("{requests:?}");
        };
        let form = request.get_child("x", ns::DATA_FORMS).unwrap();
        let values: Vec<String> = form
            .children()
            .map(|field| field.children().next().unwrap().text())
            .collect();
        assert_eq!(values, [NS_SEARCH, "ann*", "1", "1"]);
    }

    #[test]
    fn people_come_in_either_form() {
        let plain = element(
            "<query xmlns='jabber:iq:search'><item jid='ann@example.org'>\
             <first>Ann</first><last>Smith</last><nick/></item>\
             <item jid='example.org'><nick>nobody</nick></item></query>",
        );
        let form = element(
            "<query xmlns='jabber:iq:search'><x xmlns='jabber:x:data' type='result'>\
             <reported><field var='jid'/></reported><item><field var='jid'>\
             <value>ann@example.org</value></field><field var='fn'><value>Ann Smith</value>\
             </field></item></x></query>",
        );
        for answer in [plain, form] {
            let people = read_people(&answer);
            let [ann] = &people[..] else {
                panic!("{people:?}");
            };
            assert_eq!(
                (ann.id.as_str(), ann.name.as_str()),
                ("ann@example.org", "Ann Smith")
            );
        }
        let plain = Form::read(&element(
            "<query xmlns='jabber:iq:search'><instructions/><first/><nick/></query>",
        ));
        assert_eq!(plain.requests("ann", false).len(), 2);
    }
}
