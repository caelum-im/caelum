//! Publishing to private PEP nodes: storage of the account that only its own
//! clients see (XEP-0223).

use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::ns;

/// Publishes `payload` as the item `id` of `node`, which keeps every item
/// and shows them to nobody else.
pub fn publish_private(node: &str, id: &str, payload: Element) -> Element {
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
                        .append(field("pubsub#max_items", "max"))
                        .append(field("pubsub#send_last_published_item", "never"))
                        .append(field("pubsub#access_model", "whitelist"))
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
