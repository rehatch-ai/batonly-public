// The one place the subscription warning reaches the Rust side (G21): the real
// `share_own_devices` command, which keeps a small record in the connector's
// data folder. Reading never fails the screen: no answer counts as "no record".
import { api, type OwnDevicesRecord } from "./api";

export const ownDevicesApi = {
  read: async (): Promise<OwnDevicesRecord | null> => {
    try {
      return await api.shareOwnDevices();
    } catch {
      return null;
    }
  },
  confirm: (providers: string[], agentVersion: string | null): Promise<OwnDevicesRecord | null> =>
    api.shareOwnDevices(providers, agentVersion),
};
