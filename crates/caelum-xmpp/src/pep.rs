// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Publishing to private PEP nodes: storage of the account that only its own
//! clients see (XEP-0223).

use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::ns;

/// Publishes `payload` as the item `id` of `node`, which keeps every item
/// and shows them to nobody else.
pub fn publish_private(node: &str, id: &str, payload: Element) -> Element {
    let more = [
        ("pubsub#max_items", "max"),
        ("pubsub#send_last_published_item", "never"),
    ];
    publish_with(node, id, payload, &more)
}

/// Publishes `payload` as the only item of a node nobody else sees. Asks
/// for no more than that, as another client may have made the node.
pub fn publish_private_item(node: &str, id: &str, payload: Element) -> Element {
    publish_with(node, id, payload, &[])
}

fn publish_with(node: &str, id: &str, payload: Element, more: &[(&str, &str)]) -> Element {
    let value = |value: &str| {
        Element::builder("value", ns::DATA_FORMS)
            .append(value)
            .build()
    };
    let field = |var: &str, content: &str| {
        Element::builder("field", ns::DATA_FORMS)
            .attr(xml_ncname!("var").into(), var)
            .append(value(content))
            .build()
    };
    let form_type = Element::builder("field", ns::DATA_FORMS)
        .attr(xml_ncname!("var").into(), "FORM_TYPE")
        .attr(xml_ncname!("type").into(), "hidden")
        .append(value("http://jabber.org/protocol/pubsub#publish-options"))
        .build();
    Element::builder("pubsub", ns::PUBSUB)
        .append(
            Element::builder("publish", ns::PUBSUB)
                .attr(xml_ncname!("node").into(), node)
                .append(
                    Element::builder("item", ns::PUBSUB)
                        .attr(xml_ncname!("id").into(), id)
                        .append(payload)
                        .build(),
                )
                .build(),
        )
        .append(
            Element::builder("publish-options", ns::PUBSUB)
                .append(
                    Element::builder("x", ns::DATA_FORMS)
                        .attr(xml_ncname!("type").into(), "submit")
                        .append(form_type)
                        .append(field("pubsub#persist_items", "true"))
                        .append(field("pubsub#access_model", "whitelist"))
                        .append_all(more.iter().map(|(var, value)| field(var, value)))
                        .build(),
                )
                .build(),
        )
        .build()
}

/// Asks for every item of a node.
pub fn items_request(node: &str) -> Element {
    Element::builder("pubsub", ns::PUBSUB)
        .append(
            Element::builder("items", ns::PUBSUB)
                .attr(xml_ncname!("node").into(), node)
                .build(),
        )
        .build()
}
