import { type SubmitEvent, useState } from "react";
import type {
  EnrollmentToken,
  Site,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Act } from "./App";
import * as api from "./api";

export function Sites({ sites, act }: { sites: Site[]; act: Act }) {
  const [name, setName] = useState("");
  const [added, setAdded] = useState<{
    site: string;
    token: EnrollmentToken;
  }>();

  async function addSite(event: SubmitEvent) {
    event.preventDefault();
    if (await act(() => api.addSite(name))) setName("");
  }

  function addRouter(site: Site) {
    act(async () =>
      setAdded({ site: site.name, token: await api.addToken(site.id) }),
    );
  }

  return (
    <>
      <h2>Sites</h2>
      {sites.length === 0 && <p>Add a site first. Routers belong to a site.</p>}
      {sites.map((site) => (
        <div key={site.id} className="row">
          <span>{site.name}</span>
          <button type="button" onClick={() => addRouter(site)}>
            Add router
          </button>
        </div>
      ))}
      <form className="row" onSubmit={addSite}>
        <input
          placeholder="New site"
          aria-label="New site"
          maxLength={64}
          required
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
        <button type="submit">Add site</button>
      </form>
      {added && (
        <section>
          <h2>Add a router to {added.site}</h2>
          <p>
            Install the agent on the router, then run this there. The token
            works for one hour and is shown only once. The router then shows up
            in the list above, where you approve it.
          </p>
          <pre>{commands(added.token)}</pre>
          <button type="button" onClick={() => setAdded(undefined)}>
            Done
          </button>
        </section>
      )}
    </>
  );
}

function commands({ url, token }: EnrollmentToken) {
  return `uci set openwrt-mgmt.agent.url='${url}'
uci set openwrt-mgmt.agent.token='${token}'
uci set openwrt-mgmt.agent.enabled='1'
uci commit openwrt-mgmt
/etc/init.d/openwrt-mgmt-recover enable
/etc/init.d/openwrt-mgmt enable
/etc/init.d/openwrt-mgmt restart`;
}
