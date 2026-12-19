//! Describe only the interfaces this object actually supports.
type Property = (&'static str, &'static str, bool);
type Method = (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
);
pub(super) fn xml(interfaces: &[String], cache: bool) -> String {
    let mut xml=String::from("<node><interface name=\"org.freedesktop.DBus.Introspectable\"><method name=\"Introspect\"><arg type=\"s\" direction=\"out\"/></method></interface><interface name=\"org.freedesktop.DBus.Peer\"><method name=\"Ping\"/></interface><interface name=\"org.freedesktop.DBus.Properties\"><method name=\"Get\"><arg type=\"s\" direction=\"in\"/><arg type=\"s\" direction=\"in\"/><arg type=\"v\" direction=\"out\"/></method><method name=\"GetAll\"><arg type=\"s\" direction=\"in\"/><arg type=\"a{sv}\" direction=\"out\"/></method><method name=\"Set\"><arg type=\"s\" direction=\"in\"/><arg type=\"s\" direction=\"in\"/><arg type=\"v\" direction=\"in\"/></method></interface>");
    if cache {
        xml.push_str("<interface name=\"org.a11y.atspi.Cache\"><method name=\"GetItems\"><arg type=\"a((so)(so)(so)iiassusau)\" direction=\"out\"/></method></interface>");
    }
    for interface in interfaces {
        xml.push_str(&format!("<interface name=\"{interface}\">"));
        let (properties, methods): (&[Property], &[Method]) = match interface.as_str() {
            "org.a11y.atspi.Accessible" => (
                &[
                    ("Name", "s", false),
                    ("Description", "s", false),
                    ("Parent", "(so)", false),
                    ("ChildCount", "i", false),
                    ("Locale", "s", false),
                    ("AccessibleId", "s", false),
                    ("HelpText", "s", false),
                ],
                &[
                    ("GetChildren", &[], &["a(so)"]),
                    ("GetChildAtIndex", &["i"], &["(so)"]),
                    ("GetIndexInParent", &[], &["i"]),
                    ("GetRole", &[], &["u"]),
                    ("GetRoleName", &[], &["s"]),
                    ("GetLocalizedRoleName", &[], &["s"]),
                    ("GetState", &[], &["au"]),
                    ("GetAttributes", &[], &["a{ss}"]),
                    ("GetInterfaces", &[], &["as"]),
                    ("GetApplication", &[], &["(so)"]),
                    ("GetRelationSet", &[], &["a(ua(so))"]),
                ],
            ),
            "org.a11y.atspi.Application" => (
                &[
                    ("ToolkitName", "s", false),
                    ("Version", "s", false),
                    ("ToolkitVersion", "s", false),
                    ("AtspiVersion", "s", false),
                    ("Id", "i", true),
                ],
                &[
                    ("GetLocale", &["u"], &["s"]),
                    ("GetApplicationBusAddress", &[], &["s"]),
                ],
            ),
            "org.a11y.atspi.Component" => (
                &[],
                &[
                    ("GetExtents", &["u"], &["(iiii)"]),
                    ("GetPosition", &["u"], &["i", "i"]),
                    ("GetSize", &[], &["i", "i"]),
                    ("Contains", &["i", "i", "u"], &["b"]),
                    ("GetLayer", &[], &["u"]),
                    ("GetMDIZOrder", &[], &["n"]),
                    ("GetAlpha", &[], &["d"]),
                    ("GrabFocus", &[], &["b"]),
                ],
            ),
            "org.a11y.atspi.Action" => (
                &[("NActions", "i", false)],
                &[
                    ("GetActions", &[], &["a(sss)"]),
                    ("DoAction", &["i"], &["b"]),
                    ("GetName", &["i"], &["s"]),
                    ("GetLocalizedName", &["i"], &["s"]),
                    ("GetDescription", &["i"], &["s"]),
                    ("GetKeyBinding", &["i"], &["s"]),
                ],
            ),
            "org.a11y.atspi.Text" => (
                &[("CharacterCount", "i", false), ("CaretOffset", "i", false)],
                &[
                    ("GetText", &["i", "i"], &["s"]),
                    ("GetCharacterAtOffset", &["i"], &["i"]),
                    ("GetStringAtOffset", &["i", "u"], &["s", "i", "i"]),
                    ("GetTextAtOffset", &["i", "u"], &["s", "i", "i"]),
                    ("GetCharacterExtents", &["i", "u"], &["i", "i", "i", "i"]),
                    ("GetRangeExtents", &["i", "i", "u"], &["(iiii)"]),
                    ("GetOffsetAtPoint", &["i", "i", "u"], &["i"]),
                    ("GetNSelections", &[], &["i"]),
                    ("GetSelection", &["i"], &["i", "i"]),
                    ("SetCaretOffset", &["i"], &["b"]),
                    ("AddSelection", &["i", "i"], &["b"]),
                    ("SetSelection", &["i", "i", "i"], &["b"]),
                    ("RemoveSelection", &["i"], &["b"]),
                ],
            ),
            "org.a11y.atspi.EditableText" => (
                &[],
                &[
                    ("SetTextContents", &["s"], &["b"]),
                    ("InsertText", &["i", "s", "i"], &["b"]),
                    ("DeleteText", &["i", "i"], &["b"]),
                ],
            ),
            "org.a11y.atspi.Value" => (
                &[
                    ("MinimumValue", "d", false),
                    ("MaximumValue", "d", false),
                    ("MinimumIncrement", "d", false),
                    ("CurrentValue", "d", true),
                    ("Text", "s", false),
                ],
                &[],
            ),
            _ => (&[], &[]),
        };
        xml.push_str("<property name=\"version\" type=\"u\" access=\"read\"/>");
        for (name, signature, writable) in properties {
            xml.push_str(&format!(
                "<property name=\"{name}\" type=\"{signature}\" access=\"{}\"/>",
                if *writable { "readwrite" } else { "read" }
            ));
        }
        for (name, inputs, outputs) in methods {
            xml.push_str(&format!("<method name=\"{name}\">"));
            for (direction, args) in [("in", *inputs), ("out", *outputs)] {
                for signature in args {
                    xml.push_str(&format!(
                        "<arg type=\"{signature}\" direction=\"{direction}\"/>"
                    ));
                }
            }
            xml.push_str("</method>");
        }
        xml.push_str("</interface>");
    }
    xml.push_str("</node>");
    xml
}
