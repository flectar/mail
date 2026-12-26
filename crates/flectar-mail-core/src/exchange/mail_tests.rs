//! The answers below follow the examples of Microsoft's EWS reference and
//! how-to pages: GetFolder, SyncFolderHierarchy, SyncFolderItems and
//! GetItem, with the prefixes and namespaces Exchange writes.

use super::*;

/// An answer of `operation` holding `messages`.
fn answer(operation: &str, messages: &str) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">"#,
            r#"<s:Header><h:ServerVersionInfo MajorVersion="15" MinorVersion="2" MajorBuildNumber="1544" MinorBuildNumber="4" xmlns:h="http://schemas.microsoft.com/exchange/services/2006/types"/></s:Header>"#,
            r#"<s:Body><m:{operation}Response xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types">"#,
            "<m:ResponseMessages>{messages}</m:ResponseMessages>",
            "</m:{operation}Response></s:Body></s:Envelope>",
        ),
        operation = operation,
        messages = messages,
    )
}

fn messages(answer: &str) -> Vec<Element> {
    xml::parse(answer).unwrap().child("Body").unwrap().children[0]
        .child("ResponseMessages")
        .unwrap()
        .children
        .clone()
}

#[test]
fn folder_ids_and_problems_come_in_request_order() {
    let answer = answer(
        "GetFolder",
        concat!(
            r#"<m:GetFolderResponseMessage ResponseClass="Success"><m:ResponseCode>NoError</m:ResponseCode>"#,
            r#"<m:Folders><t:Folder><t:FolderId Id="AQMkADAwATM0MDAAMS1hNjM2LTJmYWUtMDACLTAwCgAuAAADu" ChangeKey="AQAAABYAAAD"/></t:Folder></m:Folders>"#,
            "</m:GetFolderResponseMessage>",
            r#"<m:GetFolderResponseMessage ResponseClass="Error"><m:MessageText>The specified folder could not be found in the store.</m:MessageText>"#,
            "<m:ResponseCode>ErrorFolderNotFound</m:ResponseCode><m:DescriptiveLinkKey>0</m:DescriptiveLinkKey><m:Folders/>",
            "</m:GetFolderResponseMessage>",
        ),
    );
    let messages = messages(&answer);
    assert_eq!(messages.len(), 2);
    assert_eq!(
        folder_element(&messages[0]).and_then(|folder| id_of(folder, "FolderId")),
        Some("AQMkADAwATM0MDAAMS1hNjM2LTJmYWUtMDACLTAwCgAuAAADu".to_owned())
    );
    let problem = outcome(&messages[1]).unwrap_err();
    assert_eq!(problem.code(), "ErrorFolderNotFound");
    assert_eq!(
        problem.text.as_deref(),
        Some("The specified folder could not be found in the store.")
    );
}

#[test]
fn a_busy_server_asks_to_wait_in_a_response_message() {
    // Status 200 with ErrorServerBusy and its back-off, as a Value of
    // MessageXml and as an element of its own.
    for details in [
        r#"<t:Value Name="BackOffMilliseconds">30000</t:Value>"#,
        "<t:BackOffMilliseconds>30000</t:BackOffMilliseconds>",
    ] {
        let answer = answer(
            "SyncFolderItems",
            &format!(
                concat!(
                    r#"<m:SyncFolderItemsResponseMessage ResponseClass="Error">"#,
                    "<m:MessageText>The server cannot service this request right now. Try again later.</m:MessageText>",
                    "<m:ResponseCode>ErrorServerBusy</m:ResponseCode>",
                    "<m:MessageXml>{details}</m:MessageXml>",
                    "</m:SyncFolderItemsResponseMessage>",
                ),
                details = details
            ),
        );
        let problem = item_page(&messages(&answer)[0]).unwrap_err();
        assert_eq!(problem.code(), "ErrorServerBusy");
        assert_eq!(problem.back_off, Some(Duration::from_secs(30)));
        assert!(matches!(
            problem.into_error("mail.example.com"),
            CoreError::RateLimited { .. }
        ));
    }
}

#[test]
fn folder_changes_name_their_folders_and_whether_they_can_hold_mail() {
    // As in "How to: Synchronize folders by using EWS in Exchange".
    let answer = answer(
        "SyncFolderHierarchy",
        concat!(
            r#"<m:SyncFolderHierarchyResponseMessage ResponseClass="Success">"#,
            "<m:ResponseCode>NoError</m:ResponseCode>",
            "<m:SyncState>H4sIAAA</m:SyncState>",
            "<m:IncludesLastFolderInRange>true</m:IncludesLastFolderInRange>",
            "<m:Changes>",
            r#"<t:Create><t:Folder><t:FolderId Id="AAMkADM=" ChangeKey="AQAAABY"/></t:Folder></t:Create>"#,
            r#"<t:Create><t:CalendarFolder><t:FolderId Id="AAMkCal=" ChangeKey="AgAAABY"/></t:CalendarFolder></t:Create>"#,
            r#"<t:Update><t:Folder><t:FolderId Id="AAMkADMzM=" ChangeKey="AQAAABYAA"/><t:ParentFolderId Id="AQMkO67A==" ChangeKey="AQAAAA=="/><t:FolderClass>IPF.Note</t:FolderClass><t:DisplayName>Meeting Notes</t:DisplayName></t:Folder></t:Update>"#,
            r#"<t:Create><t:SearchFolder><t:FolderId Id="AAMkSearch="/></t:SearchFolder></t:Create>"#,
            r#"<t:Delete><t:FolderId Id="AAMkGone=" ChangeKey="AQAAAA=="/></t:Delete>"#,
            "</m:Changes>",
            "</m:SyncFolderHierarchyResponseMessage>",
        ),
    );
    let page = hierarchy_page(&messages(&answer)[0]).unwrap();
    assert_eq!(page.state, "H4sIAAA");
    assert!(page.last);
    assert_eq!(
        page.changes,
        [
            FolderChange::Changed {
                id: "AAMkADM=".into(),
                mail: true
            },
            FolderChange::Changed {
                id: "AAMkCal=".into(),
                mail: false
            },
            FolderChange::Changed {
                id: "AAMkADMzM=".into(),
                mail: true
            },
            FolderChange::Changed {
                id: "AAMkSearch=".into(),
                mail: false
            },
            FolderChange::Deleted {
                id: "AAMkGone=".into()
            },
        ]
    );
}

#[test]
fn folders_read_their_place_name_class_and_whether_they_are_hidden() {
    let folder = |id: &str, class: &str, hidden: &str| {
        format!(
            concat!(
                r#"<m:GetFolderResponseMessage ResponseClass="Success"><m:ResponseCode>NoError</m:ResponseCode><m:Folders><t:Folder>"#,
                r#"<t:FolderId Id="{id}" ChangeKey="AQAAABYAAAD"/>"#,
                r#"<t:ParentFolderId Id="AAMkRoot=" ChangeKey="AQAAAA=="/>"#,
                "{class}<t:DisplayName>Projects &amp; plans</t:DisplayName>",
                r#"<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x10f4" PropertyType="Boolean"/><t:Value>{hidden}</t:Value></t:ExtendedProperty>"#,
                "</t:Folder></m:Folders></m:GetFolderResponseMessage>",
            ),
            id = id,
            class = class,
            hidden = hidden,
        )
    };
    let answer = answer(
        "GetFolder",
        &[
            folder("a", "<t:FolderClass>IPF.Note</t:FolderClass>", "false"),
            folder(
                "b",
                "<t:FolderClass>IPF.Note.OutlookHomepage</t:FolderClass>",
                "false",
            ),
            folder("c", "", "false"),
            folder(
                "d",
                "<t:FolderClass>IPF.StickyNote</t:FolderClass>",
                "false",
            ),
            folder("e", "<t:FolderClass>IPF.Note</t:FolderClass>", "true"),
            folder("f", "<t:FolderClass>IPF.Notes</t:FolderClass>", "false"),
        ]
        .concat(),
    );
    let folders = messages(&answer)
        .iter()
        .map(|message| folder_info(message).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        folders[0],
        FolderInfo {
            id: "a".into(),
            parent_id: Some("AAMkRoot=".into()),
            name: "Projects & plans".into(),
            mail: true,
            hidden: false,
        }
    );
    let kinds = folders
        .iter()
        .map(|folder| (folder.mail, folder.hidden))
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            (true, false),
            (true, false),
            // No class, as the system folders that hold mail.
            (true, false),
            (false, false),
            (true, true),
            // Not a subclass of IPF.Note.
            (false, false),
        ]
    );
}

#[test]
fn property_tags_compare_as_numbers() {
    assert_eq!(property_tag("0x10f4"), Some(0x10F4));
    assert_eq!(property_tag("0x10F4"), Some(0x10F4));
    assert_eq!(property_tag("4340"), Some(0x10F4));
    assert_eq!(property_tag("0x007D"), Some(0x7D));
    assert_eq!(property_tag("hidden"), None);
}

#[test]
fn item_changes_keep_their_order_kinds_and_receipt_times() {
    // As in "How to: Synchronize items by using EWS in Exchange", with the
    // receipt time asked for and a calendar item among the messages.
    let answer = answer(
        "SyncFolderItems",
        concat!(
            r#"<m:SyncFolderItemsResponseMessage ResponseClass="Success">"#,
            "<m:ResponseCode>NoError</m:ResponseCode>",
            "<m:SyncState>H4sIAAAAAAAEAO29B2AcSZY==</m:SyncState>",
            "<m:IncludesLastItemInRange>false</m:IncludesLastItemInRange>",
            "<m:Changes>",
            r#"<t:Create><t:Message><t:ItemId Id="q04QAAAA==" ChangeKey="CQAAABYAAABh"/><t:DateTimeReceived>2013-08-29T15:22:10Z</t:DateTimeReceived></t:Message></t:Create>"#,
            r#"<t:Create><t:MeetingRequest><t:ItemId Id="meet=" ChangeKey="CwAAAB"/><t:DateTimeReceived>2013-08-29T16:20:10Z</t:DateTimeReceived></t:MeetingRequest></t:Create>"#,
            r#"<t:Create><t:CalendarItem><t:ItemId Id="cal=" ChangeKey="DwAAAB"/></t:CalendarItem></t:Create>"#,
            r#"<t:Create><t:Item><t:ItemId Id="item=" ChangeKey="CQAAAB"/><t:DateTimeReceived>2013-08-29T17:00:00Z</t:DateTimeReceived></t:Item></t:Create>"#,
            r#"<t:Update><t:PostItem><t:ItemId Id="post=" ChangeKey="CQAAAA=="/><t:DateTimeReceived>2013-08-28T04:07:38Z</t:DateTimeReceived></t:PostItem></t:Update>"#,
            r#"<t:ReadFlagChange><t:ItemId Id=" q07AAAAA==" ChangeKey="CQAAAA=="/><t:IsRead>false</t:IsRead></t:ReadFlagChange>"#,
            r#"<t:ReadFlagChange><t:ItemId Id="q08AAAAA==" ChangeKey="CQAAAA=="/><t:IsRead>true</t:IsRead></t:ReadFlagChange>"#,
            r#"<t:Delete><t:ItemId Id=" q1AwAAAA==" ChangeKey="CQAAAA=="/></t:Delete>"#,
            "</m:Changes>",
            "</m:SyncFolderItemsResponseMessage>",
        ),
    );
    let page = item_page(&messages(&answer)[0]).unwrap();
    assert_eq!(page.state, "H4sIAAAAAAAEAO29B2AcSZY==");
    assert!(!page.last);
    assert_eq!(
        page.changes,
        [
            ItemChange::Created {
                id: "q04QAAAA==".into(),
                kind: ItemKind::Message,
                received_ms: Some(1_377_789_730_000),
            },
            ItemChange::Created {
                id: "meet=".into(),
                kind: ItemKind::Message,
                received_ms: Some(1_377_793_210_000),
            },
            ItemChange::Created {
                id: "cal=".into(),
                kind: ItemKind::Other,
                received_ms: None,
            },
            ItemChange::Created {
                id: "item=".into(),
                kind: ItemKind::Item,
                received_ms: Some(1_377_795_600_000),
            },
            ItemChange::Updated {
                id: "post=".into(),
                kind: ItemKind::Post,
                received_ms: Some(1_377_662_858_000),
            },
            ItemChange::ReadChanged {
                id: "q07AAAAA==".into(),
                read: false,
            },
            ItemChange::ReadChanged {
                id: "q08AAAAA==".into(),
                read: true,
            },
            ItemChange::Deleted {
                id: "q1AwAAAA==".into()
            },
        ]
    );
}

#[test]
fn an_invalid_sync_state_is_reported_with_its_code() {
    // As in the SyncFolderHierarchy operation's error example.
    let answer = answer(
        "SyncFolderHierarchy",
        concat!(
            r#"<m:SyncFolderHierarchyResponseMessage ResponseClass="Error">"#,
            "<m:MessageText>Synchronization state data is corrupted or otherwise invalid.</m:MessageText>",
            "<m:ResponseCode>ErrorInvalidSyncStateData</m:ResponseCode>",
            "<m:DescriptiveLinkKey>0</m:DescriptiveLinkKey>",
            "<m:SyncState/><m:IncludesLastFolderInRange>true</m:IncludesLastFolderInRange>",
            "</m:SyncFolderHierarchyResponseMessage>",
        ),
    );
    let problem = hierarchy_page(&messages(&answer)[0]).unwrap_err();
    assert_eq!(problem.code(), "ErrorInvalidSyncStateData");
}

/// A GetItem response message for a message with every property the sync
/// reads, as Exchange 2019 writes them.
fn message_item(id: &str, folder: &str, transport: Option<&str>) -> String {
    let transport = transport
        .map(|headers| {
            format!(
                r#"<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x7d" PropertyType="String"/><t:Value>{}</t:Value></t:ExtendedProperty>"#,
                xml::escape(headers)
            )
        })
        .unwrap_or_default();
    format!(
        concat!(
            r#"<m:GetItemResponseMessage ResponseClass="Success"><m:ResponseCode>NoError</m:ResponseCode><m:Items><t:Message>"#,
            r#"<t:ItemId Id="{id}" ChangeKey="CQAAABYAAAD"/>"#,
            r#"<t:ParentFolderId Id="{folder}" ChangeKey="AQAAAA=="/>"#,
            "<t:ItemClass>IPM.Note</t:ItemClass>",
            "<t:Subject>Quarterly numbers</t:Subject>",
            "<t:DateTimeReceived>2026-11-03T09:15:00Z</t:DateTimeReceived>",
            "<t:Size>48213</t:Size>",
            "<t:Importance>High</t:Importance>",
            "<t:InReplyTo>&lt;question@example.com&gt;</t:InReplyTo>",
            "<t:IsDraft>false</t:IsDraft>",
            "<t:DateTimeSent>2026-11-03T09:14:58Z</t:DateTimeSent>",
            "<t:HasAttachments>true</t:HasAttachments>",
            "{transport}",
            "<t:Flag><t:FlagStatus>Flagged</t:FlagStatus></t:Flag>",
            "<t:ToRecipients>",
            "<t:Mailbox><t:Name>Ana Lima</t:Name><t:EmailAddress>ana@example.com</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType><t:MailboxType>Mailbox</t:MailboxType></t:Mailbox>",
            "<t:Mailbox><t:Name>Former colleague</t:Name><t:EmailAddress>/O=EXAMPLE/OU=EXCHANGE ADMINISTRATIVE GROUP/CN=RECIPIENTS/CN=FORMER</t:EmailAddress><t:RoutingType>EX</t:RoutingType></t:Mailbox>",
            "</t:ToRecipients>",
            "<t:CcRecipients><t:Mailbox><t:EmailAddress>team@example.com</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></t:Mailbox></t:CcRecipients>",
            "<t:From><t:Mailbox><t:Name>Bo Chen</t:Name><t:EmailAddress>bo@example.com</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></t:Mailbox></t:From>",
            "<t:InternetMessageId>&lt;numbers@example.com&gt;</t:InternetMessageId>",
            "<t:IsRead>false</t:IsRead>",
            "<t:References>&lt;start@example.com&gt; &lt;question@example.com&gt;</t:References>",
            "<t:ReplyTo><t:Mailbox><t:Name>Numbers desk</t:Name><t:EmailAddress>numbers@example.com</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></t:Mailbox></t:ReplyTo>",
            "</t:Message></m:Items></m:GetItemResponseMessage>",
        ),
        id = id,
        folder = folder,
        transport = transport,
    )
}

#[test]
fn messages_read_their_properties() {
    let answer = answer(
        "GetItem",
        &[
            message_item("AAMkItem=", "AAMkInbox=", None),
            concat!(
                r#"<m:GetItemResponseMessage ResponseClass="Error">"#,
                "<m:MessageText>The specified object was not found in the store.</m:MessageText>",
                "<m:ResponseCode>ErrorItemNotFound</m:ResponseCode>",
                "<m:DescriptiveLinkKey>0</m:DescriptiveLinkKey><m:Items/>",
                "</m:GetItemResponseMessage>",
            )
            .to_owned(),
        ]
        .concat(),
    );
    let messages = messages(&answer);
    let message = item(&messages[0]).unwrap();
    assert_eq!(message.id, "AAMkItem=");
    assert_eq!(message.folder_id.as_deref(), Some("AAMkInbox="));
    assert_eq!(message.item_class.as_deref(), Some("IPM.Note"));
    assert_eq!(message.subject.as_deref(), Some("Quarterly numbers"));
    assert_eq!(message.received_ms, Some(1_793_697_300_000));
    assert_eq!(message.sent_ms, Some(1_793_697_298_000));
    assert_eq!(message.size, Some(48_213));
    assert!(message.has_attachments);
    assert_eq!(message.importance, Some(Importance::High));
    assert!(!message.is_draft);
    assert!(!message.is_read);
    assert!(message.flagged());
    assert_eq!(
        message.from,
        Some(Address {
            name: Some("Bo Chen".into()),
            email: "bo@example.com".into()
        })
    );
    // The Exchange address of someone who left has no internet address.
    assert_eq!(
        message.to,
        [Address {
            name: Some("Ana Lima".into()),
            email: "ana@example.com".into()
        }]
    );
    assert_eq!(message.cc[0].email, "team@example.com");
    assert!(message.bcc.is_empty());
    assert_eq!(
        message.reply_to,
        [Address {
            name: Some("Numbers desk".into()),
            email: "numbers@example.com".into()
        }]
    );
    assert_eq!(message.message_id.as_deref(), Some("<numbers@example.com>"));
    assert_eq!(message.transport_headers, None);
    assert_eq!(item(&messages[1]).unwrap_err().code(), "ErrorItemNotFound");
}

#[test]
fn mail_never_delivered_takes_its_headers_from_its_properties() {
    let answer = answer("GetItem", &message_item("a", "b", None));
    let headers = item(&messages(&answer)[0]).unwrap().headers();
    assert_eq!(headers.message_id.as_deref(), Some("numbers@example.com"));
    assert_eq!(
        headers.references,
        ["question@example.com", "start@example.com"]
    );
    assert_eq!(
        headers.reference_chain,
        ["start@example.com", "question@example.com"]
    );
    assert_eq!(headers.subject, "Quarterly numbers");
    assert_eq!(headers.from.unwrap().email, "bo@example.com");
    assert_eq!(headers.to.len(), 1);
    assert_eq!(headers.reply_to[0].email, "numbers@example.com");
    assert_eq!(headers.date_ms, Some(1_793_697_298_000));
    assert_eq!(headers.importance, Importance::High);
    assert!(!headers.is_automated);
    assert!(headers.authentication_stamp.is_none());
}

#[test]
fn delivered_mail_takes_its_headers_from_its_transport_headers() {
    let transport = concat!(
        "Microsoft Mail Internet Headers Version 2.0\r\n",
        "Received: from mx.example.net (192.0.2.1) by mail.example.com\r\n",
        "Authentication-Results: mail.example.com; dkim=pass header.d=example.net\r\n",
        "From: Newsletter <news@example.net>\r\n",
        "Reply-To: Editors <editors@example.net>\r\n",
        "To: ana@example.com\r\n",
        "Subject: =?utf-8?q?Caf=C3=A9_news?=\r\n",
        "Date: Tue, 3 Nov 2026 09:14:58 +0000\r\n",
        "Message-ID: <news-1@example.net>\r\n",
        "List-Unsubscribe: <https://example.net/u/1>\r\n",
        "List-Id: Example news <news.example.net>\r\n",
        "List-Post: <mailto:news@lists.example.net>\r\n",
        "Content-Type: text/plain\r\n",
    );
    let answer = answer("GetItem", &message_item("a", "b", Some(transport)));
    let message = item(&messages(&answer)[0]).unwrap();
    assert!(message.transport_headers.is_some());
    let headers = message.headers();
    assert_eq!(headers.message_id.as_deref(), Some("news-1@example.net"));
    assert_eq!(headers.subject, "Café news");
    assert_eq!(headers.from.unwrap().email, "news@example.net");
    assert_eq!(headers.reply_to[0].email, "editors@example.net");
    assert_eq!(
        headers.list_unsubscribe.as_deref(),
        Some("<https://example.net/u/1>")
    );
    assert_eq!(headers.list_id.as_deref(), Some("news.example.net"));
    assert_eq!(headers.list_post.as_deref(), Some("news@lists.example.net"));
    assert!(headers.is_automated);
    assert!(headers.authentication_stamp.is_some());
    // The item's importance is what the mailbox shows.
    assert_eq!(headers.importance, Importance::High);
}

#[test]
fn transport_headers_without_a_message_id_give_way_to_the_properties() {
    let answer = answer(
        "GetItem",
        &message_item("a", "b", Some("X-Spam: no\r\nX-Other: yes\r\n")),
    );
    let headers = item(&messages(&answer)[0]).unwrap().headers();
    assert_eq!(headers.message_id.as_deref(), Some("numbers@example.com"));
    assert_eq!(headers.subject, "Quarterly numbers");
}

#[test]
fn read_receipts_are_reports() {
    let item = Item {
        item_class: Some("REPORT.IPM.Note.IPNRN".into()),
        message_id: Some("<receipt@example.com>".into()),
        ..Item::default()
    };
    let headers = item.headers();
    assert!(headers.disposition_report);
    assert!(headers.is_automated);
    let bounce = Item {
        item_class: Some("REPORT.IPM.Note.NDR".into()),
        ..Item::default()
    };
    let headers = bounce.headers();
    assert!(!headers.disposition_report);
    assert!(headers.is_automated);
}

#[test]
fn ews_times_read_with_and_without_zones() {
    assert_eq!(date_ms("2013-08-29T15:22:10Z"), Some(1_377_789_730_000));
    assert_eq!(
        date_ms("2013-08-29T17:22:10+02:00"),
        Some(1_377_789_730_000)
    );
    assert_eq!(date_ms("2013-08-29T15:22:10.250Z"), Some(1_377_789_730_250));
    assert_eq!(date_ms("2013-08-29T15:22:10"), Some(1_377_789_730_000));
    assert_eq!(date_ms("yesterday"), None);
}

/// A GetItem answer with the MIME content `mime`, base64 wrapped at 76
/// characters.
fn mime_answer(mime: &[u8]) -> String {
    let encoded = BASE64.encode(mime);
    let wrapped = encoded
        .as_bytes()
        .chunks(76)
        .map(|line| std::str::from_utf8(line).unwrap())
        .collect::<Vec<_>>()
        .join("\r\n");
    answer(
        "GetItem",
        &format!(
            concat!(
                r#"<m:GetItemResponseMessage ResponseClass="Success"><m:ResponseCode>NoError</m:ResponseCode><m:Items><t:Message>"#,
                r#"<t:MimeContent CharacterSet="UTF-8">{wrapped}</t:MimeContent>"#,
                r#"<t:ItemId Id="AAMkItem=" ChangeKey="CQAAAB"/>"#,
                "</t:Message></m:Items></m:GetItemResponseMessage>",
            ),
            wrapped = wrapped
        ),
    )
}

#[test]
fn mime_content_decodes_as_it_is_read() {
    let mime = b"From: bo@example.com\r\nSubject: Hi\r\n\r\nHello\r\n".repeat(5_000);
    assert_eq!(mime_content(&mime_answer(&mime)), Some(Ok(mime.clone())));
    // The empty message of a draft never written.
    assert_eq!(mime_content(&mime_answer(b"")), Some(Ok(Vec::new())));
}

#[test]
fn mime_content_reports_problems_and_malformed_answers() {
    let missing = answer(
        "GetItem",
        concat!(
            r#"<m:GetItemResponseMessage ResponseClass="Error">"#,
            "<m:MessageText>The specified object was not found in the store.</m:MessageText>",
            "<m:ResponseCode>ErrorItemNotFound</m:ResponseCode><m:Items/>",
            "</m:GetItemResponseMessage>",
        ),
    );
    assert_eq!(
        mime_content(&missing).unwrap().unwrap_err().code(),
        "ErrorItemNotFound"
    );
    let busy = answer(
        "GetItem",
        concat!(
            r#"<m:GetItemResponseMessage ResponseClass="Error">"#,
            "<m:MessageText>An internal server error occurred. The operation failed.</m:MessageText>",
            "<m:ResponseCode>ErrorInternalServerError</m:ResponseCode>",
            r#"<m:MessageXml><t:Value Name="InnerErrorResponseCode">ErrorServerBusy</t:Value><t:Value Name="BackOffMilliseconds">5000</t:Value></m:MessageXml>"#,
            "</m:GetItemResponseMessage>",
        ),
    );
    let problem = mime_content(&busy).unwrap().unwrap_err();
    assert_eq!(problem.code(), "ErrorServerBusy");
    assert_eq!(problem.back_off, Some(Duration::from_secs(5)));
    // No content, content that isn't base64, and an answer cut short.
    let empty = answer(
        "GetItem",
        r#"<m:GetItemResponseMessage ResponseClass="Success"><m:ResponseCode>NoError</m:ResponseCode><m:Items><t:Message/></m:Items></m:GetItemResponseMessage>"#,
    );
    assert_eq!(
        mime_content(&empty).unwrap().unwrap_err().code(),
        crate::exchange::soap::MALFORMED
    );
    let garbled = mime_answer(b"Hello").replace("SGVsbG8=", "SGVsb*8=");
    assert_eq!(mime_content(&garbled), None);
    let whole = mime_answer(b"Hello");
    assert_eq!(mime_content(&whole[..whole.len() / 2]), None);
    assert_eq!(mime_content("<html>Sign in</html>"), None);
}

#[test]
fn requests_name_ids_escaped() {
    assert_eq!(
        folder_ids(&["a\"b".into()]),
        r#"<t:FolderId Id="a&quot;b"/>"#
    );
    assert_eq!(
        item_ids(&["AAMk+/=".into(), "x".into()]),
        r#"<t:ItemId Id="AAMk+/="/><t:ItemId Id="x"/>"#
    );
    assert_eq!(sync_state(None), "");
    assert_eq!(sync_state(Some("H4s=")), "<m:SyncState>H4s=</m:SyncState>");
}
