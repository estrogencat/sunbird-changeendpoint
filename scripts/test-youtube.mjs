import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

const source = readFileSync(new URL("../crates/runtime/src/youtube.js", import.meta.url), "utf8");
const script = source + "(false);";
const origin = "https://www.youtube.com";
const embed = origin + "/embed/a1234567890";
const ad = { playerAds: [{}], adPlacements: [], adSlots: [], adBreakHeartbeatParams: {} };
const video = { videoDetails: { title: "Test" }, streamingData: { formats: [] } };

function install(page) {
    class PlayerResponse extends Response {}
    const globals = { location: new URL(page), Response: PlayerResponse };
    runInNewContext(script, globals);
    const reader = PlayerResponse.prototype.json;
    runInNewContext(script, globals);
    assert.equal(PlayerResponse.prototype.json, reader);
    return (path, body) => {
        const res = new PlayerResponse(body);
        return Object.defineProperty(res, "url", { value: new URL(path, page).href });
    };
}

test("direct and prefetched player responses retain the video on both domains", async () => {
    for (const page of [embed, embed.replace("youtube.com", "youtube-nocookie.com")]) {
        const response = install(page);
        const player = { ...ad, ...video };
        const json = response("/youtubei/v1/player?key=test", JSON.stringify(player));
        assert.deepEqual(await json.json(), video);
        await assert.rejects(json.text(), TypeError);
        const nested = { endpoint: { watchEndpoint: { unserializedPrefetchData: { playerResponse: player } } } };
        const prefix = ")]}'\n";
        const text = await response("/youtubei/v1/navigation/resolve_url", prefix + JSON.stringify(nested)).text();
        nested.endpoint.watchEndpoint.unserializedPrefetchData.playerResponse = video;
        assert.equal(text, prefix + JSON.stringify(nested));
    }
});

test("other pages, origins, paths and non-player bodies pass through", async () => {
    const path = "/youtubei/v1/player";
    const body = JSON.stringify(ad);
    for (const page of [origin + "/watch", embed.replace("youtube.com", "youtube.com.example.org")]) {
        assert.equal(await install(page)(path, body).text(), body);
    }
    const response = install(embed);
    for (const url of [path + "_metadata", "/youtubei/v1/browse", "https://example.org" + path]) {
        assert.deepEqual(await response(url, body).json(), ad);
    }
    for (const text of ["<error>", "null", ' { "videoDetails": {} } ', ""]) {
        assert.equal(await response(path, text).text(), text);
    }
    await assert.rejects(response(path, "<error>").json(), SyntaxError);
});

test("desktop also filters inline and nested player responses", () => {
    class PlayerResponse extends Response {}
    const context = { location: new URL(embed), Response: PlayerResponse };
    runInNewContext(source + "(true);", context);
    context.body = JSON.stringify({ playerResponse: { ...video, ...ad } });
    const result = runInNewContext("JSON.stringify(JSON.parse(body))", context);
    assert.deepEqual(JSON.parse(result), { playerResponse: video });
});
