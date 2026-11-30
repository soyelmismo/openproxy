use super::*;
use futures_util::StreamExt;

#[tokio::test]
async fn repeated_same_or_empty_tool_id_does_not_reopen_tool_use_block() {
    let chunks = vec![
        Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",\"function\":{\"name\":\"search\",\"arguments\":\"{\\\"q\\\":\"}}]}}]}\n\n",
        ),
        Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",\"function\":{\"arguments\":\"\\\"rust\\\"\"}}]}}]}\n\n",
        ),
        Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"\",\"function\":{\"arguments\":\"}\"}}]}}]}\n\n",
        ),
        Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
        ),
    ];

    let mut stream = OpenAIToAnthropicSseStream::new(
        futures_util::stream::iter(chunks),
        "msg_wave4".to_string(),
        "claude-sonnet".to_string(),
    );
    let mut combined = String::new();
    while let Some(Ok(bytes)) = stream.next().await {
        combined.push_str(&String::from_utf8_lossy(&bytes));
    }

    let tool_starts = combined.matches("\"type\":\"tool_use\"").count();
    assert_eq!(
        tool_starts, 1,
        "same/empty tool_call id must not reopen tool_use blocks; got:\n{combined}"
    );
    assert!(combined.contains("input_json_delta"));
}
