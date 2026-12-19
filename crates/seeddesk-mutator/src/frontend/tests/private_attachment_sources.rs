use super::*;
use crate::attachments::{read_transcript_picture_file, video_thumbnail_with_timeout};

#[test]
fn unsent_private_picture_supports_thumbnail_full_view_and_copy_without_publication() {
    let (_temporary, store) = test_chat_store();
    let directory = store
        .attachment_directory("62626262626262626262626262626262")
        .unwrap();
    let bytes = seeddesk_core::png::encode_rgba(2, 1, &[255, 0, 0, 255, 0, 255, 0, 255]).unwrap();
    let mut prepared = PreparedAttachment::stage(&directory, png_kind(), &bytes, 11).unwrap();
    let logical = prepared.final_path();
    let payload = prepared.stage_path.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME);
    prepared.checkpoint_committed();
    drop(prepared);
    assert!(!logical.exists());

    let drawn = read_transcript_picture(&logical).expect("the private draft has a thumbnail");
    assert!(drawn.width > 0 && drawn.height > 0);
    let (kind, copied) = read_transcript_picture_file(&logical).unwrap();
    assert_eq!(kind.mime_type, "image/png");
    assert_eq!(copied, bytes, "Copy reads the complete private picture");
    let full = read_full_transcript_picture(&logical, (2, 1)).unwrap();
    assert_eq!((full.width, full.height), (2, 1));
    assert_eq!(full.rgb, [255, 0, 0, 0, 255, 0]);

    assert!(!logical.exists(), "reading a draft must not publish it");
    assert_eq!(fs::read(payload).unwrap(), bytes);
}

#[test]
fn unsent_private_video_uses_its_logical_suffix_without_publication() {
    let (temporary, store) = test_chat_store();
    let source = temporary.path().join("unsent.MP4");
    write_test_video(&source);
    let bytes = fs::read(&source).unwrap();
    let directory = store
        .attachment_directory("63636363636363636363636363636363")
        .unwrap();
    let mut prepared = PreparedAttachment::stage_dropped_file(&directory, &source, 12).unwrap();
    let logical = prepared.final_path();
    let payload = prepared.stage_path.join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME);
    assert!(is_video_attachment_leaf(
        logical.file_name().unwrap().to_str().unwrap()
    ));
    assert!(!is_video_attachment_leaf(
        payload.file_name().unwrap().to_str().unwrap()
    ));
    prepared.checkpoint_committed();
    drop(prepared);
    fs::remove_file(source).unwrap();
    assert!(!logical.exists());

    let drawn = video_thumbnail_with_timeout(&logical, TEST_LOADED_PROCESS_DEADLINE)
        .expect("the logical video filename resolves to its private bytes");
    assert!(drawn.width > 0 && drawn.height > 0);
    assert!(
        !logical.exists(),
        "thumbnail extraction must not publish the video"
    );
    assert_eq!(fs::read(payload).unwrap(), bytes);
}
