// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What the two sides of a call agree on, as WebRTC writes it (SDP) and as
//! Jingle does: XEP-0167 with the feedback, header extensions and sources of
//! XEP-0293, 0294 and 0339, the bundle of XEP-0338, and the transport of
//! XEP-0176 with the fingerprint of XEP-0320. XEP-0507 says which pictures
//! are of a screen.
//!
//! What comes from the other side goes into lines of text, so a value with a
//! line break or a stray space is left out.

use std::fmt::Write as _;

use caelum_core::SCREEN_STREAM;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;

pub const NS_JINGLE: &str = "urn:xmpp:jingle:1";
pub const NS_RTP: &str = "urn:xmpp:jingle:apps:rtp:1";
pub const NS_FEEDBACK: &str = "urn:xmpp:jingle:apps:rtp:rtcp-fb:0";
pub const NS_EXTENSIONS: &str = "urn:xmpp:jingle:apps:rtp:rtp-hdrext:0";
pub const NS_SOURCES: &str = "urn:xmpp:jingle:apps:rtp:ssma:0";
pub const NS_GROUPING: &str = "urn:xmpp:jingle:apps:grouping:0";
pub const NS_ICE: &str = "urn:xmpp:jingle:transports:ice-udp:1";
pub const NS_DTLS: &str = "urn:xmpp:jingle:apps:dtls:0";
pub const NS_CATEGORY: &str = "urn:xmpp:jingle:apps:category:0";

/// The category of a shared screen.
const SLIDES: &str = "slides";

/// Who started the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Initiator,
    Responder,
}

impl Role {
    pub fn other(self) -> Self {
        match self {
            Self::Initiator => Self::Responder,
            Self::Responder => Self::Initiator,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Initiator => "initiator",
            Self::Responder => "responder",
        }
    }
}

/// The sound or the pictures of a session, as one side describes them.
#[derive(Clone, Debug, PartialEq)]
pub struct Content {
    pub name: String,
    /// Who added it.
    pub creator: Role,
    senders: String,
    pub description: Element,
    pub transport: Element,
    /// The other side does not want it.
    refused: bool,
}

/// What two sides that look for each other know each other by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credentials {
    pub ufrag: String,
    pub pwd: String,
}

impl Credentials {
    /// Those of a `<transport/>`.
    pub fn of(transport: &Element) -> Option<Self> {
        Some(Self {
            ufrag: attr(transport, "ufrag")?.to_owned(),
            pwd: attr(transport, "pwd")?.to_owned(),
        })
    }
}

/// A word of a line: not empty, and nothing that ends the word or the line.
fn word(value: &str) -> Option<&str> {
    let clean = !value.is_empty() && !value.contains(|c: char| c.is_whitespace() || c.is_control());
    clean.then_some(value)
}

/// The rest of a line.
fn text(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && !value.contains(char::is_control)).then_some(value)
}

fn attr<'a>(element: &'a Element, name: &'a str) -> Option<&'a str> {
    word(element.attr(name)?)
}

impl Content {
    pub fn is_video(&self) -> bool {
        self.description.attr("media") == Some("video")
    }

    /// Whether it shows a screen, beside the camera's pictures.
    pub fn is_screen(&self) -> bool {
        self.is_video() && is_screen(&self.description)
    }

    /// From a `<content/>`, if it is sound or pictures over ICE.
    pub fn from_element(content: &Element) -> Option<Self> {
        let description = content.get_child("description", NS_RTP)?;
        if !matches!(description.attr("media"), Some("audio" | "video")) {
            return None;
        }
        Some(Self {
            name: attr(content, "name")?.to_owned(),
            creator: match content.attr("creator") {
                Some("responder") => Role::Responder,
                _ => Role::Initiator,
            },
            senders: content.attr("senders").unwrap_or("both").to_owned(),
            description: description.clone(),
            transport: content.get_child("transport", NS_ICE)?.clone(),
            refused: false,
        })
    }

    /// This one as the other side has it, who does not want it.
    pub fn refuse(&self) -> Self {
        Self {
            refused: true,
            ..self.clone()
        }
    }

    fn shell(&self) -> tokio_xmpp::minidom::ElementBuilder {
        Element::builder("content", NS_JINGLE)
            .attr(xml_ncname!("creator").into(), self.creator.name())
            .attr(xml_ncname!("name").into(), self.name.as_str())
    }

    pub fn to_element(&self) -> Element {
        self.shell()
            .attr(xml_ncname!("senders").into(), self.senders.as_str())
            .append(self.description.clone())
            .append(self.transport.clone())
            .build()
    }

    /// What the two sides use to find each other, if it is of use in SDP.
    pub fn credentials(&self) -> Option<Credentials> {
        Credentials::of(&self.transport)
    }

    /// Who greets whom, as its side said.
    pub fn setup(&self) -> Option<&str> {
        attr(self.transport.get_child("fingerprint", NS_DTLS)?, "setup")
    }

    /// Has the two sides look for each other anew, from no addresses on.
    pub fn restart(&mut self, with: &Credentials, setup: Option<&str>) {
        let mut transport = Element::builder("transport", NS_ICE)
            .attr(xml_ncname!("ufrag").into(), with.ufrag.as_str())
            .attr(xml_ncname!("pwd").into(), with.pwd.as_str());
        if let Some(fingerprint) = self.transport.get_child("fingerprint", NS_DTLS) {
            let of = |name| fingerprint.attr(name);
            transport = transport.append(
                Element::builder("fingerprint", NS_DTLS)
                    .attr(xml_ncname!("hash").into(), of("hash"))
                    .attr(xml_ncname!("setup").into(), setup.or(of("setup")))
                    .append(fingerprint.text()),
            );
        }
        self.transport = transport.build();
    }

    pub fn candidates(&self) -> impl Iterator<Item = &Element> {
        let children = self.transport.children();
        children.filter(|c| c.is("candidate", NS_ICE))
    }

    /// Only how it is reached, by these addresses more.
    pub fn with_candidates(&self, candidates: impl IntoIterator<Item = Element>) -> Element {
        let mut transport = Element::builder("transport", NS_ICE);
        for (name, value) in [
            (xml_ncname!("ufrag"), self.transport.attr("ufrag")),
            (xml_ncname!("pwd"), self.transport.attr("pwd")),
        ] {
            transport = transport.attr(name.into(), value);
        }
        self.shell()
            .append(transport.append_all(candidates).build())
            .build()
    }
}

fn is_screen(description: &Element) -> bool {
    let mut children = description.children();
    children.any(|c| c.is("category", NS_CATEGORY) && c.attr("name") == Some(SLIDES))
}

/// Whether a request says that its contents share one connection.
pub fn is_bundled(jingle: &Element) -> bool {
    let mut children = jingle.children();
    children.any(|c| c.is("group", NS_GROUPING) && c.attr("semantics") == Some("BUNDLE"))
}

/// The `<group/>` that says that all contents share one connection.
pub fn bundle(contents: &[Content]) -> Element {
    contents
        .iter()
        .fold(
            Element::builder("group", NS_GROUPING).attr(xml_ncname!("semantics").into(), "BUNDLE"),
            |group, content| {
                group.append(
                    Element::builder("content", NS_GROUPING)
                        .attr(xml_ncname!("name").into(), content.name.as_str()),
                )
            },
        )
        .build()
}

/// A media section of an SDP.
struct Section<'a> {
    media: &'a str,
    port: &'a str,
    formats: Vec<&'a str>,
    attributes: Vec<(&'a str, &'a str)>,
}

impl<'a> Section<'a> {
    fn all<'b>(&'b self, name: &'b str) -> impl Iterator<Item = &'a str> + 'b {
        let named = self.attributes.iter().filter(move |(n, _)| *n == name);
        named.map(|(_, value)| *value)
    }

    fn get(&self, name: &str) -> Option<&'a str> {
        self.all(name).next()
    }
}

/// What `author` says in an SDP. `creator` tells who added a content of that
/// name.
pub fn from_sdp(sdp: &str, author: Role, creator: impl Fn(&str) -> Role) -> Vec<Content> {
    let mut session = Vec::new();
    let mut sections: Vec<Section<'_>> = Vec::new();
    for line in sdp.lines().map(str::trim_end) {
        if let Some(media) = line.strip_prefix("m=") {
            let mut words = media.split(' ');
            sections.push(Section {
                media: words.next().unwrap_or_default(),
                port: words.next().unwrap_or_default(),
                formats: words.skip(1).collect(),
                attributes: Vec::new(),
            });
        } else if let Some(attribute) = line.strip_prefix("a=") {
            let attribute = attribute.split_once(':').unwrap_or((attribute, ""));
            match sections.last_mut() {
                Some(section) => section.attributes.push(attribute),
                None => session.push(attribute),
            }
        }
    }
    sections
        .iter()
        .filter(|s| matches!(s.media, "audio" | "video"))
        .filter(|s| s.port != "0" || s.get("bundle-only").is_some())
        .filter_map(|section| {
            let name = section.get("mid")?;
            let shared = |name: &str| {
                let of_session = session.iter().find(|(n, _)| *n == name);
                section.get(name).or(of_session.map(|(_, value)| *value))
            };
            let sends = |role: Role| role.name();
            let senders = ["sendonly", "recvonly", "inactive"]
                .into_iter()
                .find(|direction| section.get(direction).is_some());
            Some(Content {
                name: name.to_owned(),
                creator: creator(name),
                senders: match senders {
                    Some("sendonly") => sends(author),
                    Some("recvonly") => sends(author.other()),
                    Some(_) => "none",
                    None => "both",
                }
                .to_owned(),
                description: description(section),
                transport: transport(section, shared)?,
                refused: false,
            })
        })
        .collect()
}

fn parameter(name: &str, value: &str, ns: &str) -> Element {
    Element::builder("parameter", ns)
        .attr(
            xml_ncname!("name").into(),
            Some(name).filter(|n| !n.is_empty()),
        )
        .attr(xml_ncname!("value").into(), value)
        .build()
}

fn feedback(rest: &str) -> Element {
    let (kind, more) = rest.split_once(' ').unwrap_or((rest, ""));
    if kind == "trr-int" {
        return Element::builder("rtcp-fb-trr-int", NS_FEEDBACK)
            .attr(xml_ncname!("value").into(), more)
            .build();
    }
    Element::builder("rtcp-fb", NS_FEEDBACK)
        .attr(xml_ncname!("type").into(), kind)
        .attr(
            xml_ncname!("subtype").into(),
            Some(more).filter(|m| !m.is_empty()),
        )
        .build()
}

fn description(section: &Section<'_>) -> Element {
    let mut description =
        Element::builder("description", NS_RTP).attr(xml_ncname!("media").into(), section.media);
    let stream = section.get("msid").and_then(|msid| msid.split(' ').next());
    if section.media == "video" && stream == Some(SCREEN_STREAM) {
        let category = Element::builder("category", NS_CATEGORY);
        description = description.append(category.attr(xml_ncname!("name").into(), SLIDES));
    }
    let about = |attribute: &str, id: &str| -> Vec<String> {
        section
            .all(attribute)
            .filter_map(|value| value.split_once(' '))
            .filter(|(of, _)| *of == id)
            .map(|(_, rest)| rest.to_owned())
            .collect()
    };
    for id in &section.formats {
        let Some(map) = about("rtpmap", id).into_iter().next() else {
            continue;
        };
        let mut parts = map.split('/');
        let mut payload = Element::builder("payload-type", NS_RTP)
            .attr(xml_ncname!("id").into(), *id)
            .attr(xml_ncname!("name").into(), parts.next())
            .attr(xml_ncname!("clockrate").into(), parts.next())
            .attr(
                xml_ncname!("channels").into(),
                parts.next().filter(|channels| *channels != "1"),
            );
        for one in about("fmtp", id).iter().flat_map(|p| p.split(';')) {
            let (name, value) = one.trim().split_once('=').unwrap_or(("", one.trim()));
            if !value.is_empty() {
                payload = payload.append(parameter(name, value, NS_RTP));
            }
        }
        for one in about("rtcp-fb", id) {
            payload = payload.append(feedback(&one));
        }
        description = description.append(payload);
    }
    for one in about("rtcp-fb", "*") {
        description = description.append(feedback(&one));
    }
    for one in section.all("extmap") {
        let mut words = one.split(' ');
        let id = words.next().unwrap_or_default();
        description = description.append(
            Element::builder("rtp-hdrext", NS_EXTENSIONS)
                .attr(xml_ncname!("id").into(), id.split('/').next())
                .attr(xml_ncname!("uri").into(), words.next()),
        );
    }
    if section.get("extmap-allow-mixed").is_some() {
        description = description.append(Element::builder("extmap-allow-mixed", NS_EXTENSIONS));
    }
    if section.get("rtcp-mux").is_some() {
        description = description.append(Element::builder("rtcp-mux", NS_RTP));
    }
    let mut sources: Vec<(&str, Vec<Element>)> = Vec::new();
    for one in section.all("ssrc") {
        let (id, rest) = one.split_once(' ').unwrap_or((one, ""));
        let (name, value) = rest.split_once(':').unwrap_or((rest, ""));
        // A parameter without a value has no place in some clients.
        let parameter = (!value.is_empty()).then(|| parameter(name, value, NS_SOURCES));
        match sources.iter_mut().find(|(of, _)| *of == id) {
            Some((_, parameters)) => parameters.extend(parameter),
            None => sources.push((id, parameter.into_iter().collect())),
        }
    }
    let source =
        |id: &str| Element::builder("source", NS_SOURCES).attr(xml_ncname!("ssrc").into(), id);
    for one in section.all("ssrc-group") {
        let mut words = one.split(' ');
        let group = Element::builder("ssrc-group", NS_SOURCES)
            .attr(xml_ncname!("semantics").into(), words.next());
        description = description.append(words.fold(group, |group, id| group.append(source(id))));
    }
    for (id, parameters) in sources {
        description = description.append(source(id).append_all(parameters));
    }
    description.build()
}

fn transport<'a>(
    section: &Section<'_>,
    shared: impl Fn(&str) -> Option<&'a str>,
) -> Option<Element> {
    let mut transport = Element::builder("transport", NS_ICE)
        .attr(xml_ncname!("ufrag").into(), shared("ice-ufrag")?)
        .attr(xml_ncname!("pwd").into(), shared("ice-pwd")?);
    if let Some((hash, value)) = shared("fingerprint").and_then(|f| f.split_once(' ')) {
        transport = transport.append(
            Element::builder("fingerprint", NS_DTLS)
                .attr(xml_ncname!("hash").into(), hash)
                .attr(xml_ncname!("setup").into(), shared("setup"))
                .append(value),
        );
    }
    let candidates = section.all("candidate").filter_map(candidate_element);
    Some(transport.append_all(candidates).build())
}

/// An address as Jingle writes it, from `candidate:…` or what follows that.
pub fn candidate_element(line: &str) -> Option<Element> {
    let line = line.trim();
    let line = line.strip_prefix("candidate:").unwrap_or(line);
    let words: Vec<&str> = line.split(' ').collect();
    let [
        foundation,
        component,
        protocol,
        priority,
        ip,
        port,
        "typ",
        kind,
        more @ ..,
    ] = &words[..]
    else {
        return None;
    };
    let more = |name: &str| {
        let pair = more.as_chunks::<2>().0.iter().find(|[n, _]| *n == name);
        pair.map(|[_, value]| *value)
    };
    // Unique within the session, which these are together.
    let id = format!("{foundation}-{component}-{port}");
    Some(
        Element::builder("candidate", NS_ICE)
            .attr(xml_ncname!("id").into(), id)
            .attr(xml_ncname!("foundation").into(), *foundation)
            .attr(xml_ncname!("component").into(), *component)
            .attr(
                xml_ncname!("protocol").into(),
                protocol.to_ascii_lowercase(),
            )
            .attr(xml_ncname!("priority").into(), *priority)
            .attr(xml_ncname!("ip").into(), *ip)
            .attr(xml_ncname!("port").into(), *port)
            .attr(xml_ncname!("type").into(), *kind)
            .attr(xml_ncname!("rel-addr").into(), more("raddr"))
            .attr(xml_ncname!("rel-port").into(), more("rport"))
            .attr(xml_ncname!("tcptype").into(), more("tcptype"))
            .attr(xml_ncname!("network").into(), "0")
            .attr(
                xml_ncname!("generation").into(),
                more("generation").unwrap_or("0"),
            )
            .build(),
    )
}

/// The same as SDP writes it, from `candidate:` on. None if it is only for
/// RTCP, which goes with the rest here.
pub fn candidate_line(candidate: &Element) -> Option<String> {
    if attr(candidate, "component")? != "1" {
        return None;
    }
    let mut line = format!(
        "candidate:{} {} {} {} {} {} typ {}",
        attr(candidate, "foundation")?,
        attr(candidate, "component")?,
        attr(candidate, "protocol")?,
        attr(candidate, "priority")?,
        attr(candidate, "ip")?,
        attr(candidate, "port")?,
        attr(candidate, "type")?,
    );
    if let (Some(address), Some(port)) = (attr(candidate, "rel-addr"), attr(candidate, "rel-port"))
    {
        let _ = write!(line, " raddr {address} rport {port}");
    }
    if let Some(kind) = attr(candidate, "tcptype") {
        let _ = write!(line, " tcptype {kind}");
    }
    Some(line)
}

/// All that `author` says of a session's contents, in their order there.
/// `bundled` if they share one connection.
pub fn to_sdp(contents: &[Content], author: Role, bundled: bool) -> Option<String> {
    let mut sdp = String::from("v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n");
    let names: Vec<&str> = contents
        .iter()
        .filter(|c| !c.refused)
        .map(|c| c.name.as_str())
        .collect();
    if bundled {
        let _ = write!(sdp, "a=group:BUNDLE {}\r\n", names.join(" "));
    }
    for content in contents {
        section(&mut sdp, content, author)?;
    }
    Some(sdp)
}

fn section(sdp: &mut String, content: &Content, author: Role) -> Option<()> {
    let description = &content.description;
    let media = attr(description, "media")?;
    let payloads: Vec<&Element> = description
        .children()
        .filter(|c| c.is("payload-type", NS_RTP))
        .filter(|c| attr(c, "id").is_some_and(|id| id.parse::<u8>().is_ok()))
        .collect();
    let port = if content.refused { 0 } else { 9 };
    let _ = write!(sdp, "m={media} {port} UDP/TLS/RTP/SAVPF");
    for payload in &payloads {
        let _ = write!(sdp, " {}", attr(payload, "id")?);
    }
    let _ = write!(sdp, "\r\nc=IN IP4 0.0.0.0\r\n");
    let mut line = |name: &str, value: &str| {
        let _ = match value {
            "" => write!(sdp, "a={name}\r\n"),
            _ => write!(sdp, "a={name}:{value}\r\n"),
        };
    };
    line("mid", &content.name);
    let transport = &content.transport;
    line("ice-ufrag", attr(transport, "ufrag")?);
    line("ice-pwd", attr(transport, "pwd")?);
    line("ice-options", "trickle");
    let fingerprint = transport.get_child("fingerprint", NS_DTLS)?;
    let value = fingerprint.text();
    let hash = attr(fingerprint, "hash")?;
    line("fingerprint", &format!("{hash} {}", word(value.trim())?));
    line("setup", attr(fingerprint, "setup")?);
    line(
        match content.senders.as_str() {
            _ if content.refused => "inactive",
            "none" => "inactive",
            who if who == author.name() => "sendonly",
            who if who == author.other().name() => "recvonly",
            _ => "sendrecv",
        },
        "",
    );
    let screen = media == "video" && is_screen(description);
    if screen {
        line("msid", &format!("{SCREEN_STREAM} screen"));
    }
    // There is no second port for RTCP, bundled or not.
    line("rtcp-mux", "");
    for extension in description
        .children()
        .filter(|c| c.is("rtp-hdrext", NS_EXTENSIONS))
    {
        if let (Some(id), Some(uri)) = (attr(extension, "id"), attr(extension, "uri")) {
            line("extmap", &format!("{id} {uri}"));
        }
    }
    if description.has_child("extmap-allow-mixed", NS_EXTENSIONS) {
        line("extmap-allow-mixed", "");
    }
    let feedbacks = |id: &str, of: &Element, line: &mut dyn FnMut(&str, &str)| {
        for one in of.children() {
            if one.is("rtcp-fb", NS_FEEDBACK)
                && let Some(kind) = attr(one, "type")
            {
                let more = attr(one, "subtype").map(|s| format!(" {s}"));
                line(
                    "rtcp-fb",
                    &format!("{id} {kind}{}", more.unwrap_or_default()),
                );
            } else if one.is("rtcp-fb-trr-int", NS_FEEDBACK)
                && let Some(value) = attr(one, "value")
            {
                line("rtcp-fb", &format!("{id} trr-int {value}"));
            }
        }
    };
    for payload in payloads {
        let id = attr(payload, "id")?;
        let (Some(name), Some(rate)) = (attr(payload, "name"), attr(payload, "clockrate")) else {
            continue;
        };
        let channels = attr(payload, "channels").filter(|c| *c != "1");
        let channels = channels.map(|c| format!("/{c}")).unwrap_or_default();
        line("rtpmap", &format!("{id} {name}/{rate}{channels}"));
        let parameters: Vec<String> = payload
            .children()
            .filter(|c| c.is("parameter", NS_RTP))
            .filter_map(|c| {
                let value = text(c.attr("value")?)?;
                Some(match c.attr("name").and_then(word) {
                    Some(name) => format!("{name}={value}"),
                    None => value.to_owned(),
                })
            })
            .collect();
        if !parameters.is_empty() {
            line("fmtp", &format!("{id} {}", parameters.join(";")));
        }
        feedbacks(id, payload, &mut line);
    }
    feedbacks("*", description, &mut line);
    for group in description
        .children()
        .filter(|c| c.is("ssrc-group", NS_SOURCES))
    {
        let sources: Vec<&str> = group.children().filter_map(|c| attr(c, "ssrc")).collect();
        if let Some(semantics) = attr(group, "semantics")
            && !sources.is_empty()
        {
            line("ssrc-group", &format!("{semantics} {}", sources.join(" ")));
        }
    }
    for source in description
        .children()
        .filter(|c| c.is("source", NS_SOURCES))
    {
        let Some(id) = attr(source, "ssrc") else {
            continue;
        };
        for one in source.children().filter(|c| c.name() == "parameter") {
            if let (Some(name), Some(value)) = (attr(one, "name"), one.attr("value").and_then(text))
                // It says otherwise above.
                && !(screen && name == "msid")
            {
                line("ssrc", &format!("{id} {name}:{value}"));
            }
        }
    }
    for candidate in transport.children().filter(|c| c.is("candidate", NS_ICE)) {
        if let Some(candidate) = candidate_line(candidate) {
            let value = candidate.trim_start_matches("candidate:");
            line("candidate", value);
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SDP: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n\
        a=group:BUNDLE 0 1\r\n\
        m=audio 9 UDP/TLS/RTP/SAVPF 111 101\r\nc=IN IP4 0.0.0.0\r\n\
        a=mid:0\r\na=ice-ufrag:abcd\r\na=ice-pwd:secret\r\na=ice-options:trickle\r\n\
        a=fingerprint:sha-256 AA:BB\r\na=setup:actpass\r\na=sendrecv\r\na=rtcp-mux\r\n\
        a=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level\r\na=extmap-allow-mixed\r\n\
        a=rtpmap:111 opus/48000/2\r\na=fmtp:111 minptime=10;useinbandfec=1\r\n\
        a=rtcp-fb:111 transport-cc\r\na=rtpmap:101 telephone-event/8000\r\na=fmtp:101 0-15\r\n\
        a=ssrc:1234 cname:me\r\na=ssrc:1234 msid:stream track\r\n\
        a=candidate:1 1 udp 2130706431 192.0.2.1 5000 typ host\r\n\
        a=candidate:2 1 udp 1694498815 198.51.100.1 6000 typ srflx raddr 192.0.2.1 rport 5000\r\n\
        m=video 9 UDP/TLS/RTP/SAVPF 96 97\r\nc=IN IP4 0.0.0.0\r\n\
        a=mid:1\r\na=ice-ufrag:abcd\r\na=ice-pwd:secret\r\na=ice-options:trickle\r\n\
        a=fingerprint:sha-256 AA:BB\r\na=setup:actpass\r\na=recvonly\r\na=rtcp-mux\r\n\
        a=rtpmap:96 VP8/90000\r\na=rtcp-fb:96 nack pli\r\n\
        a=rtpmap:97 rtx/90000\r\na=fmtp:97 apt=96\r\n\
        a=ssrc-group:FID 5 6\r\na=ssrc:5 cname:me\r\na=ssrc:6 cname:me\r\n";

    fn both_ways(sdp: &str) -> String {
        let contents = from_sdp(sdp, Role::Initiator, |_| Role::Initiator);
        // As it goes over the wire.
        let contents: Vec<Content> = contents
            .iter()
            .map(|content| {
                let xml = String::from(&content.to_element());
                Content::from_element(&xml.parse().unwrap()).unwrap()
            })
            .collect();
        to_sdp(&contents, Role::Initiator, true).unwrap()
    }

    #[test]
    fn a_description_comes_back_the_same() {
        assert_eq!(both_ways(SDP), SDP);
    }

    #[test]
    fn a_screen_is_told_from_the_camera() {
        let camera = SDP.replace("a=ssrc:5 cname:me", "a=msid:caelum x\r\na=ssrc:5 cname:me");
        let screen = camera.replace("a=msid:caelum x", "a=msid:caelum-screen x");
        for (sdp, shows) in [(camera, false), (screen, true)] {
            let contents = from_sdp(&sdp, Role::Initiator, |_| Role::Initiator);
            let screens: Vec<bool> = contents.iter().map(Content::is_screen).collect();
            assert_eq!(screens, [false, shows]);
            let named = both_ways(&sdp).contains("a=msid:caelum-screen screen\r\n");
            assert_eq!(named, shows);
        }
    }

    #[test]
    fn what_is_shared_or_refused_is_understood() {
        // Browsers may write some of it once for all.
        let shared = "v=0\r\na=fingerprint:sha-256 AA:BB\r\na=setup:active\r\n\
            a=ice-ufrag:u\r\na=ice-pwd:p\r\n\
            m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:a\r\na=sendonly\r\n\
            a=rtpmap:111 opus/48000/2\r\n\
            m=video 0 UDP/TLS/RTP/SAVPF 96\r\na=mid:v\r\na=rtpmap:96 VP8/90000\r\n\
            m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:d\r\n";
        let contents = from_sdp(shared, Role::Responder, |_| Role::Initiator);
        assert_eq!(contents.len(), 1);
        assert_eq!(contents[0].senders, "responder");
        // Whoever reads what the other side sends turns it round.
        let sdp = to_sdp(&contents, Role::Responder, true).unwrap();
        assert!(sdp.contains("a=sendonly\r\n") && sdp.contains("a=setup:active\r\n"));
        let sdp = to_sdp(&contents, Role::Initiator, true).unwrap();
        assert!(sdp.contains("a=recvonly\r\n"));

        let mut refused = contents;
        refused[0].refused = true;
        let sdp = to_sdp(&refused, Role::Initiator, true).unwrap();
        assert!(sdp.contains("m=audio 0 ") && sdp.contains("a=inactive\r\n"));
    }

    #[test]
    fn a_line_break_makes_no_new_line() {
        let xml = format!(
            "<content xmlns='{NS_JINGLE}' creator='initiator' name='0'>\
             <description xmlns='{NS_RTP}' media='audio'>\
             <payload-type id='111' name='opus' clockrate='48000'>\
             <parameter name='x' value='1&#10;a=evil:1'/></payload-type>\
             <rtp-hdrext xmlns='{NS_EXTENSIONS}' id='1&#13;&#10;a=evil:2' uri='urn:x'/>\
             </description>\
             <transport xmlns='{NS_ICE}' ufrag='u' pwd='p'>\
             <fingerprint xmlns='{NS_DTLS}' hash='sha-256' setup='actpass'>AA:BB</fingerprint>\
             <candidate foundation='1' component='1' protocol='udp' priority='1' \
              ip='1.2.3.4&#10;a=evil:3' port='1' type='host'/>\
             <candidate foundation='1' component='2' protocol='udp' priority='1' \
              ip='192.0.2.7' port='1' type='host'/></transport></content>"
        );
        let content = Content::from_element(&xml.parse().unwrap()).unwrap();
        let sdp = to_sdp(&[content], Role::Initiator, true).unwrap();
        assert!(!sdp.contains("evil"), "{sdp}");
        // Nor does an address of a port for RTCP alone become one of the call's.
        assert!(!sdp.contains("192.0.2.7"), "{sdp}");
        assert!(sdp.contains("a=rtpmap:111 opus/48000\r\n"));
    }
}
