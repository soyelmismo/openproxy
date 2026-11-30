use super::*;

#[test]
fn decode_base64_image_preserves_jpeg_and_webp_mime() {
    use base64::Engine as _;
    let payload = base64::engine::general_purpose::STANDARD.encode(b"dummy");

    let (bytes_jpg, mime_jpg) =
        decode_base64_image(&format!("data:image/jpeg;base64,{payload}")).expect("jpeg");
    assert_eq!(&bytes_jpg[..], b"dummy");
    assert_eq!(mime_jpg, "image/jpeg");
    let file_jpg = build_image_multipart_file("image", &mime_jpg, bytes_jpg);
    assert_eq!(file_jpg.file_name, "image.jpg");
    assert_eq!(file_jpg.content_type, "image/jpeg");

    let (bytes_webp, mime_webp) =
        decode_base64_image(&format!("data:image/webp;base64,{payload}")).expect("webp");
    assert_eq!(&bytes_webp[..], b"dummy");
    assert_eq!(mime_webp, "image/webp");
    let file_webp = build_image_multipart_file("image[]", &mime_webp, bytes_webp);
    assert_eq!(file_webp.name, "image[]");
    assert_eq!(file_webp.file_name, "image.webp");
    assert_eq!(file_webp.content_type, "image/webp");
}

#[test]
fn validate_image_edit_body_accepts_image_array_field() {
    let body = ParsedImageMultipartBody {
        model_name: "gpt-image-1".into(),
        files: vec![MultipartFile {
            name: "image[]".into(),
            file_name: "image.png".into(),
            content_type: "image/png".into(),
            bytes: bytes::Bytes::from_static(b"pngdata"),
        }],
        form_fields: vec![("prompt".into(), "combine".into())],
    };
    assert!(validate_image_edit_body(&body).is_ok());
}

#[tokio::test]
async fn parse_image_multipart_accepts_image_array_without_filename() {
    use axum::body::Body;
    use axum::http::Request;

    let boundary = "BOUNDARY123";
    let raw_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ngpt-image-1\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nadd sunglasses\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"image[]\"\r\n\r\nrawpngbytes\r\n--{boundary}--\r\n"
    );

    let req = Request::builder()
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(raw_body))
        .unwrap();

    let multipart = Multipart::from_request(req, &()).await.unwrap();
    let parsed = parse_image_multipart(multipart).await.unwrap();

    assert_eq!(parsed.model_name, "gpt-image-1");
    assert_eq!(parsed.files.len(), 1);
    assert_eq!(parsed.files[0].name, "image[]");
    assert_eq!(parsed.files[0].file_name, "image.png");
    assert_eq!(&parsed.files[0].bytes[..], b"rawpngbytes");
    assert!(validate_image_edit_body(&parsed).is_ok());
}
