//! Property: the NIP-01 codec of a relay socket reads the four relay messages that the actor uses, gives the event
//! object as its exact bytes, refuses a frame that is not one JSON array, and calls every other type `Other`; the
//! client messages are the NIP-01 text. Source of truth: the message shapes of NIP-01, written here by hand.

#![allow(clippy::unwrap_used, clippy::panic)]

mod msg {
    use bigbrotr_core::{EventId, Kind};
    use bigbrotr_net::msg::{ClientMsg, Filter, Malformed, RelayMsg, Reply};
    use bigbrotr_net::walk;

    fn sub(s: &str) -> String {
        s.to_owned()
    }

    #[test]
    fn relay_messages() {
        let event = br#"{"id":"a]}\"{[","tags":[["e","x"],[]],"content":"} ] \\"}"#;
        let frame = [br#"[ "EVENT" , "live-1" ,"#.as_slice(), event, b" ]\n"].concat();
        assert_eq!(
            RelayMsg::parse(&frame),
            Ok(RelayMsg::Event {
                sub: sub("live-1"),
                event
            })
        );
        assert_eq!(
            RelayMsg::parse(br#"["EOSE","live-1"]"#),
            Ok(RelayMsg::Eose { sub: sub("live-1") })
        );
        assert_eq!(
            RelayMsg::parse(br#"["CLOSED","r-2","rate-limited: slow \u00e9\ud83d\ude00"]"#),
            Ok(RelayMsg::Closed {
                sub: sub("r-2"),
                message: "rate-limited: slow \u{e9}\u{1f600}".to_owned(),
                params: None,
            })
        );
        // NIP-01: the fourth element of a `CLOSED` is its params, the milliseconds of `rate-limited:`. Another
        // type there is read past: the `CLOSED` still counts.
        let closed = |params: Option<&str>| {
            Ok(RelayMsg::Closed {
                sub: sub("r"),
                message: "rate-limited: x".to_owned(),
                params: params.map(str::to_owned),
            })
        };
        assert_eq!(
            RelayMsg::parse(br#"["CLOSED","r","rate-limited: x","2500"]"#),
            closed(Some("2500"))
        );
        for frame in [
            &br#"["CLOSED","r","rate-limited: x",2500]"#[..],
            br#"["CLOSED","r","rate-limited: x",{"ms":[1]}]"#,
        ] {
            assert_eq!(RelayMsg::parse(frame), closed(None));
        }
        assert_eq!(
            RelayMsg::parse(br#"["NOTICE","a\nb"]"#),
            Ok(RelayMsg::Notice {
                message: "a\nb".to_owned()
            })
        );
        // NIP-67: the third element of an `EOSE` is an array of hints, also empty or with one that nobody knows. The
        // answer has ended all the same.
        for frame in [
            &br#"["EOSE","h1",["more"]]"#[..],
            br#"["EOSE","h1",["auth","finish"]]"#,
            br#"["EOSE","h1", []]"#,
            br#"["EOSE","h1",["a hint of tomorrow",1]]"#,
        ] {
            assert_eq!(
                RelayMsg::parse(frame),
                Ok(RelayMsg::Eose { sub: sub("h1") })
            );
        }
        // An escaped subscription id is the id it names.
        assert_eq!(
            RelayMsg::parse(br#"["EOSE","l\u0069ve"]"#),
            Ok(RelayMsg::Eose { sub: sub("live") })
        );
    }

    #[test]
    fn event_value_is_delimited_not_read() {
        // admit reads the event; the codec only gives its bytes, whatever value it is.
        for value in [&b"\"text\""[..], b"12", b"null", b"[1,{\"a\":[]}]", b"{}"] {
            let frame = [&br#"["EVENT","s","#[..], value, b"]"].concat();
            assert_eq!(
                RelayMsg::parse(&frame),
                Ok(RelayMsg::Event {
                    sub: sub("s"),
                    event: value
                }),
                "{}",
                String::from_utf8_lossy(value)
            );
        }
    }

    #[test]
    fn other_types() {
        for frame in [
            &br#"["OK","ab",true,""]"#[..],
            br#"["AUTH","challenge"]"#,
            br#"["COUNT","c",{"count":1}]"#,
            br#"["NEG-MSG","n","00"]"#,
            br#"["SOMETHING"]"#,
        ] {
            assert_eq!(
                RelayMsg::parse(frame),
                Ok(RelayMsg::Other),
                "{}",
                String::from_utf8_lossy(frame)
            );
        }
    }

    /// `reply`: the `AUTH` challenge of NIP-42 and the `OK` of NIP-01, with their JSON escapes read; an `OK` with no
    /// message has an empty one. A frame that is not of the shape is no reply: the wrong type or count of elements, an
    /// id that is not 64 hex digits, bytes after the array, a cut frame, another message.
    #[test]
    fn replies() {
        let auth = |challenge: &str| {
            Some(Reply::Auth {
                challenge: challenge.to_owned(),
            })
        };
        assert_eq!(
            RelayMsg::reply(br#"["AUTH","b1d9e7"]"#),
            auth("b1d9e7"),
            "the example of docs/spec/collect.md#auth"
        );
        assert_eq!(
            RelayMsg::reply(br#" [ "AUTH" , "a\"b\\\u0000\u00e9" ] "#),
            auth("a\"b\\\0\u{e9}")
        );
        assert_eq!(RelayMsg::reply(br#"["AUTH",""]"#), auth(""));

        let id = "0f".repeat(32);
        let ok = |accepted, message: &str| {
            Some(Reply::Ok {
                id: EventId([0x0f; 32]),
                accepted,
                message: message.to_owned(),
            })
        };
        for (frame, want) in [
            (format!(r#"["OK","{id}",true,""]"#), ok(true, "")),
            (format!(r#"["OK","{id}",true]"#), ok(true, "")),
            (
                format!(r#"["OK","{id}",false,"auth-required: sign in"]"#),
                ok(false, "auth-required: sign in"),
            ),
        ] {
            assert_eq!(RelayMsg::reply(frame.as_bytes()), want, "{frame}");
        }

        for frame in [
            "".to_owned(),
            r#"["AUTH"]"#.to_owned(),
            r#"["AUTH",1]"#.to_owned(),
            r#"["AUTH",null]"#.to_owned(),
            r#"["AUTH","a","b"]"#.to_owned(),
            r#"["AUTH","a"] x"#.to_owned(),
            r#"["AUTH","a""#.to_owned(),
            r#"["auth","a"]"#.to_owned(),
            r#"["EVENT","AUTH","a"]"#.to_owned(),
            r#"["NOTICE","a"]"#.to_owned(),
            format!(r#"["OK","{id}"]"#),
            format!(r#"["OK","{id}","true",""]"#),
            format!(r#"["OK","{id}",1,""]"#),
            format!(r#"["OK","{id}",true,1]"#),
            format!(r#"["OK","{id}",true,"","x"]"#),
            format!(r#"["OK","{}",true,""]"#, &id[1..]),
            format!(r#"["OK","{id}0f",true,""]"#),
            format!(r#"["OK","{}",true,""]"#, "zz".repeat(32)),
        ] {
            assert_eq!(RelayMsg::reply(frame.as_bytes()), None, "{frame}");
        }
    }

    #[test]
    fn malformed_frames() {
        for frame in [
            &b""[..],
            b"   ",
            b"{}",
            b"[]",
            b"[1]",
            b"[\"EVENT\"]",
            b"[\"EVENT\",\"s\"]",
            b"[\"EVENT\",\"s\",]",
            b"[\"EVENT\",\"s\",{\"a\":1}",
            b"[\"EVENT\",\"s\",{\"a\":\"}\"]",
            b"[\"EVENT\",\"s\",{},{}]",
            b"[\"EVENT\",\"s\",{}] x",
            b"[\"EOSE\",1]",
            b"[\"EOSE\",\"s\",\"t\"]",
            b"[\"EOSE\",\"s\",[\"more\"]",
            b"[\"EOSE\",\"s\",[\"more\"],1]",
            b"[\"CLOSED\",\"s\"]",
            b"[\"CLOSED\",\"s\",\"m\",]",
            b"[\"CLOSED\",\"s\",\"m\",\"1\",\"2\"]",
            b"[\"NOTICE\"]",
            b"[\"NOTICE\",\"a\x01\"]",
            b"[\"NOTICE\",\"\\x\"]",
            b"[\"NOTICE\",\"\\ud83d\"]",
            b"[\"NOTICE\",\"\xff\"]",
            b"[\"EOSE\",\"s\"",
            b"[\"EO",
        ] {
            assert_eq!(
                RelayMsg::parse(frame),
                Err(Malformed),
                "{}",
                String::from_utf8_lossy(frame)
            );
        }
    }

    #[test]
    fn deep_nesting_needs_no_stack() {
        let depth = 1_000_000;
        let event = ["[".repeat(depth), "]".repeat(depth)].concat();
        let frame = format!(r#"["EVENT","s",{event}]"#);
        assert_eq!(
            RelayMsg::parse(frame.as_bytes()),
            Ok(RelayMsg::Event {
                sub: sub("s"),
                event: event.as_bytes()
            })
        );
    }

    #[test]
    fn client_messages() {
        let req = |filter| {
            ClientMsg::Req {
                sub: sub("live-3"),
                filter,
            }
            .encode()
        };
        assert_eq!(
            req(Filter {
                limit: Some(0),
                ..Filter::default()
            }),
            r#"["REQ","live-3",{"limit":0}]"#
        );
        assert_eq!(
            req(Filter {
                since: Some(1_700_000_000),
                ..Filter::default()
            }),
            r#"["REQ","live-3",{"since":1700000000}]"#
        );
        assert_eq!(
            req(Filter {
                kinds: None,
                since: Some(10),
                until: Some(20),
                limit: None
            }),
            r#"["REQ","live-3",{"since":10,"until":20}]"#
        );
        // The live `REQ` that lists the kept kinds (docs/spec/config.md#filters, "the REQ and NEG-OPEN filters list the kept kinds").
        assert_eq!(
            req(Filter {
                kinds: Some(vec![Kind(1), Kind(30023)].into()),
                limit: Some(0),
                ..Filter::default()
            }),
            r#"["REQ","live-3",{"kinds":[1,30023],"limit":0}]"#
        );
        assert_eq!(req(Filter::default()), r#"["REQ","live-3",{}]"#);
        assert_eq!(
            ClientMsg::Close { sub: sub("r-1") }.encode(),
            r#"["CLOSE","r-1"]"#
        );
        // NIP-01 and NIP-42: the event object is the second element, its bytes as they are.
        let event = bigbrotr_replay::fixtures::synthetic(1).remove(0);
        let json = String::from_utf8(event.to_json()).unwrap();
        assert_eq!(
            ClientMsg::Event { json: json.clone() }.encode(),
            format!(r#"["EVENT",{json}]"#)
        );
        assert_eq!(
            ClientMsg::Auth { event }.encode(),
            format!(r#"["AUTH",{json}]"#)
        );
        let page = |kinds| {
            ClientMsg::ReqPage {
                sub: sub("h7"),
                filter: walk::Filter {
                    since: 1_793_491_200,
                    until: 1_796_083_199,
                    kinds,
                    limit: 500,
                },
            }
            .encode()
        };
        // The wire example of docs/spec/collect.md#req-walk.
        assert_eq!(
            page(None),
            r#"["REQ","h7",{"since":1793491200,"until":1796083199,"limit":500}]"#
        );
        assert_eq!(
            page(Some(vec![Kind(1), Kind(30023)])),
            r#"["REQ","h7",{"since":1793491200,"until":1796083199,"kinds":[1,30023],"limit":500}]"#
        );
        let mut low = [0u8; 32];
        low[31] = 0x0a;
        let ids = vec![EventId(low), EventId([0xff; 32])];
        assert_eq!(
            ClientMsg::ReqIds {
                sub: sub("history"),
                ids
            }
            .encode(),
            format!(
                r#"["REQ","history",{{"ids":["{}0a","{}"],"limit":2}}]"#,
                "00".repeat(31),
                "ff".repeat(32)
            )
        );
    }
}
