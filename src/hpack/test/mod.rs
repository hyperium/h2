mod fixture;
mod fuzz;

#[cfg(test)]
mod sensitive_tests {
    use crate::hpack::{
        header::{BytesStr, Header},
        Decoder, Encoder,
    };
    use bytes::BytesMut;
    use std::io::Cursor;
    use std::ops::ControlFlow;

    #[test]
    fn never_indexed_field_round_trips() {
        let mut encoder = Encoder::new(4096, 4096);
        let mut decoder = Decoder::new(4096);

        let mut dst = BytesMut::new();
        let mut secret = http::HeaderValue::from_static("s1");
        secret.set_sensitive(true);
        encoder.encode(
            vec![Header::Field {
                name: Some(http::HeaderName::from_static("x-secret")),
                value: secret,
            }],
            &mut dst,
        );

        let mut encoded = dst;
        let mut cursor = Cursor::new(&mut encoded);
        let mut decoded = None;
        decoder
            .decode(&mut cursor, |header| {
                decoded = Some(header);
                ControlFlow::Continue(())
            })
            .unwrap();

        match decoded.unwrap() {
            Header::Field { value, .. } => {
                assert!(value.is_sensitive());
                assert_eq!(value.as_bytes(), b"s1");
            }
            other => panic!("expected field, got {:?}", other),
        }
    }

    #[test]
    fn test_decoder_raw_sensitive_literal_parsing() {
        let mut decoder = Decoder::new(4096);
        let mut raw = BytesMut::new();
        raw.extend_from_slice(&[0x10, 13]);
        raw.extend_from_slice(b"authorization");
        raw.extend_from_slice(&[10]);
        raw.extend_from_slice(b"secret-123");

        let mut encoded = raw;
        let mut cursor = Cursor::new(&mut encoded);
        let mut decoded = None;
        decoder
            .decode(&mut cursor, |header| {
                decoded = Some(header);
                ControlFlow::Continue(())
            })
            .unwrap();

        match decoded.unwrap() {
            Header::Field { value, .. } => {
                assert!(value.is_sensitive());
                assert_eq!(value.as_bytes(), b"secret-123");
            }
            other => panic!("expected field, got {:?}", other),
        }
    }

    #[test]
    fn test_roundtrip_header_sensitivity_matrix() {
        let cases: [(Header, &str); 2] = [
            (
                Header::AuthoritySensitive(BytesStr::from_static("secure.example")),
                "authority",
            ),
            (
                Header::PathSensitive(BytesStr::from_static("/secret")),
                "path",
            ),
        ];

        for (input, kind) in cases {
            let mut encoder = Encoder::new(4096, 4096);
            let mut decoder = Decoder::new(4096);
            let mut dst = BytesMut::new();
            let input: Header<Option<http::HeaderName>> = input.clone().into();
            encoder.encode(std::iter::once(input), &mut dst);

            let mut encoded = dst;
            let mut cursor = Cursor::new(&mut encoded);
            let mut decoded = None;
            decoder
                .decode(&mut cursor, |header| {
                    decoded = Some(header);
                    ControlFlow::Continue(())
                })
                .unwrap();

            let header = decoded.unwrap();
            assert!(header.is_sensitive());
            match (kind, header) {
                ("authority", Header::AuthoritySensitive(value)) => {
                    assert_eq!(value.as_str(), "secure.example");
                }
                ("path", Header::PathSensitive(value)) => {
                    assert_eq!(value.as_str(), "/secret");
                }
                (_, other) => panic!("unexpected sensitive pseudo-header: {:?}", other),
            }
        }
    }

    #[test]
    fn test_sensitive_headers_never_touch_dynamic_table() {
        let mut encoder = Encoder::new(4096, 4096);
        let name = http::HeaderName::from_static("x-secret");
        let mut value = http::HeaderValue::from_static("token");
        value.set_sensitive(true);
        let header = Header::Field {
            name: Some(name.clone()),
            value,
        };

        let size = encoder.table.size();
        let len = encoder.table.len();
        let mut dst = BytesMut::new();
        encoder.encode(std::iter::once(header), &mut dst);

        assert_eq!(encoder.table.size(), size);
        assert_eq!(encoder.table.len(), len);
    }

    #[test]
    fn test_sensitive_and_normal_values_with_same_name_keep_table_behavior() {
        let mut encoder = Encoder::new(4096, 4096);

        let mut normal = http::HeaderValue::from_static("same");
        normal.set_sensitive(false);
        let normal_header = Header::Field {
            name: Some(http::HeaderName::from_static("x-token")),
            value: normal,
        };
        let mut dst = BytesMut::new();
        encoder.encode(std::iter::once(normal_header), &mut dst);
        assert!(encoder.table.len() > 0);

        let mut sensitive = http::HeaderValue::from_static("same");
        sensitive.set_sensitive(true);
        let sensitive_header = Header::Field {
            name: Some(http::HeaderName::from_static("x-token")),
            value: sensitive,
        };
        let table_len = encoder.table.len();
        encoder.encode(std::iter::once(sensitive_header), &mut dst);
        assert_eq!(encoder.table.len(), table_len);
    }

    #[test]
    fn sensitive_static_name_is_never_indexed_and_table_unchanged() {
        let mut encoder = Encoder::new(4096, 4096);
        let mut dst = BytesMut::new();
        let mut value = http::HeaderValue::from_static("12345");
        value.set_sensitive(true);
        let header = Header::Field {
            name: Some(http::HeaderName::from_static("authorization")),
            value,
        };

        let table_size = encoder.table.size();
        let table_len = encoder.table.len();
        encoder.encode(std::iter::once(header.into()), &mut dst);

        assert_eq!(dst.first(), Some(&0x1f));
        assert_eq!(encoder.table.size(), table_size);
        assert_eq!(encoder.table.len(), table_len);
    }

    #[test]
    fn sensitive_exact_dynamic_match_is_never_indexed() {
        let mut encoder = Encoder::new(4096, 4096);
        let name = http::HeaderName::from_static("x-token");

        let mut plain = http::HeaderValue::from_static("same-value");
        plain.set_sensitive(false);
        let mut dst = BytesMut::new();
        encoder.encode(
            std::iter::once(
                Header::Field {
                    name: Some(name.clone()),
                    value: plain,
                }
                .into(),
            ),
            &mut dst,
        );
        assert_eq!(encoder.table.len(), 1);

        let mut sensitive = http::HeaderValue::from_static("same-value");
        sensitive.set_sensitive(true);
        let mut sensitive_dst = BytesMut::new();
        encoder.encode(
            std::iter::once(
                Header::Field {
                    name: Some(name),
                    value: sensitive,
                }
                .into(),
            ),
            &mut sensitive_dst,
        );

        assert_eq!(encoder.table.len(), 1);
        assert_ne!(sensitive_dst.first(), Some(&0xbe));
    }

    #[test]
    fn test_roundtrip_mixed_sensitivity_sequence() {
        let mut encoder = Encoder::new(4096, 4096);
        let mut decoder = Decoder::new(4096);

        let mut plain = http::HeaderValue::from_static("value1");
        plain.set_sensitive(false);
        let mut secret = http::HeaderValue::from_static("token-secret");
        secret.set_sensitive(true);
        let mut plain_again = http::HeaderValue::from_static("value2");
        plain_again.set_sensitive(false);

        let headers = vec![
            Header::Field {
                name: Some(http::HeaderName::from_static("x-custom")),
                value: plain,
            }
            .into(),
            Header::Field {
                name: Some(http::HeaderName::from_static("authorization")),
                value: secret,
            }
            .into(),
            Header::Field {
                name: Some(http::HeaderName::from_static("x-custom")),
                value: plain_again,
            }
            .into(),
        ];

        let mut dst = BytesMut::new();
        encoder.encode(headers, &mut dst);
        let mut encoded = dst;
        let mut cursor = Cursor::new(&mut encoded);
        let mut decoded = Vec::new();
        decoder
            .decode(&mut cursor, |header| {
                decoded.push(header);
                ControlFlow::Continue(())
            })
            .unwrap();

        assert_eq!(decoded.len(), 3);
        match &decoded[0] {
            Header::Field { name, value } => {
                assert_eq!(name, "x-custom");
                assert_eq!(value, "value1");
                assert!(!value.is_sensitive());
            }
            other => panic!("expected field, got {:?}", other),
        }
        match &decoded[1] {
            Header::Field { name, value } => {
                assert_eq!(name, "authorization");
                assert_eq!(value, "token-secret");
                assert!(value.is_sensitive());
            }
            other => panic!("expected field, got {:?}", other),
        }
        match &decoded[2] {
            Header::Field { name, value } => {
                assert_eq!(name, "x-custom");
                assert_eq!(value, "value2");
                assert!(!value.is_sensitive());
            }
            other => panic!("expected field, got {:?}", other),
        }
    }

    #[test]
    fn test_consecutive_sensitive_headers_same_name() {
        let mut encoder = Encoder::new(4096, 4096);
        let mut dst = BytesMut::new();
        let name = http::HeaderName::from_static("authorization");

        let mut first = http::HeaderValue::from_static("token-one");
        first.set_sensitive(true);
        let mut second = http::HeaderValue::from_static("token-two");
        second.set_sensitive(true);

        encoder.encode(
            vec![
                Header::Field {
                    name: Some(name.clone()),
                    value: first,
                }
                .into(),
                Header::Field {
                    name: Some(name),
                    value: second,
                }
                .into(),
            ],
            &mut dst,
        );

        assert_eq!(encoder.table.len(), 0);
        assert_eq!(encoder.table.size(), 0);
    }

    #[test]
    fn sensitive_pseudo_header_new_preserves_variant() {
        let authority = Header::new(
            bytes::Bytes::from_static(b":authority"),
            bytes::Bytes::from_static(b"secure.example"),
            true,
        )
        .unwrap();
        assert!(matches!(authority, Header::AuthoritySensitive(_)));

        let path = Header::new(
            bytes::Bytes::from_static(b":path"),
            bytes::Bytes::from_static(b"/secret"),
            true,
        )
        .unwrap();
        assert!(matches!(path, Header::PathSensitive(_)));
    }

    #[test]
    fn sensitive_header_does_not_preserve_nameless_index() {
        let mut encoder = Encoder::new(4096, 4096);
        let mut dst = BytesMut::new();

        let mut value = http::HeaderValue::from_static("secret");
        value.set_sensitive(true);
        let headers = vec![
            Header::Field {
                name: Some(http::HeaderName::from_static("authorization")),
                value,
            }
            .into(),
            Header::Field {
                name: None,
                value: http::HeaderValue::from_static("unexpected"),
            }
            .into(),
        ];

        encoder.encode(headers, &mut dst);
        assert_eq!(encoder.table.len(), 0);
    }
}
