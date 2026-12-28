// WebView document-start script. Only the embedded player's own responses change.
;(function (desktop) {
    if (!["https://www.youtube.com", "https://www.youtube-nocookie.com"].includes(location.origin)
        || !location.pathname.startsWith("/embed/")) return;

    const proto = Response.prototype;
    const marker = Symbol.for("youtube.embed.adFilter");
    if (proto[marker]) return;

    const parse = JSON.parse;
    function filter(data) {
        let changed = false;
        const prefetch = data?.endpoint?.watchEndpoint?.unserializedPrefetchData;
        for (const player of [data, data?.playerResponse, prefetch?.playerResponse]) {
            if (!player || typeof player !== "object") continue;
            for (const key of ["adSlots", "adPlacements", "playerAds", "adBreakHeartbeatParams"]) {
                if (Object.prototype.hasOwnProperty.call(player, key)) {
                    delete player[key];
                    changed = true;
                }
            }
        }
        return changed;
    }

    if (desktop) {
        JSON.parse = function (...args) {
            const data = parse.apply(this, args);
            filter(data);
            return data;
        };
    }
    const player = location.origin + "/youtubei/v1/";
    const endpoints = new Set([player + "player", player + "navigation/resolve_url"]);
    for (const method of ["text", "json"]) {
        const read = proto[method];
        proto[method] = async function () {
            const value = await read.call(this);
            const url = this.url || "";
            if (desktop ? method === "text" && !url.includes("/youtubei/v1/")
                        : !endpoints.has(url.split(/[?#]/, 1)[0])) return value;
            if (method === "json") {
                filter(value);
                return value;
            }

            // Some text responses have YouTube's anti-XSSI prefix.
            const prefix = value.match(/^\)\]\}'\r?\n/)?.[0] ?? "";
            try {
                const parsed = parse(value.slice(prefix.length));
                if (filter(parsed)) return prefix + JSON.stringify(parsed);
            } catch {
                // Leave non-JSON error pages to the player.
            }
            return value;
        };
    }
    Object.defineProperty(proto, marker, { value: true });
})
