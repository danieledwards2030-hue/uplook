// What the validator knows about the original's exports: where each module lives,
// which ops read the local time zone, and which exports the protocol cannot reach.

/** Module name in an op, and its file under the original's core/. */
export const MODULES: Record<string, string> = {
  telemetry: "telemetry.ts",
  energyBuckets: "energyBuckets.ts",
  energySummary: "energySummary.ts",
  latencyBuckets: "latencyBuckets.ts",
  latencySummary: "latencySummary.ts",
  throughputTracker: "throughputTracker.ts",
  clientUsage: "clientUsage.ts",
  clientHistory: "clientHistory.ts",
  clientTotals: "clientTotals.ts",
  dataMeter: "dataMeter.ts",
  dataMeterAlert: "dataMeterAlert.ts",
  schedule: "schedule.ts",
  devicePause: "devicePause.ts",
  deviceGroup: "deviceGroup.ts",
  ipAddress: "ipAddress.ts",
  routerPresence: "routerPresence.ts",
  routerNetworks: "routerNetworks.ts",
  routerConfigUpdate: "routerConfigUpdate.ts",
  routerClientUpdate: "routerClientUpdate.ts",
  dishConfigUpdate: "dishConfigUpdate.ts",
  postmortem: "postmortem.ts",
  uptimeSummary: "uptimeSummary.ts",
  alertDefinitions: "alertDefinitions.ts",
  alertEngine: "alertEngine.ts",
  alertNotification: "alertNotification.ts",
  routerEndpoint: "routerEndpoint.ts",
  dishEndpoint: "dishEndpoint.ts",
  hostNetworkIdentity: "hostNetworkIdentity.ts",
  routerDial: "routerDial.ts",
  dishClient: "dishClient.ts",
  grpcWeb: "grpcWeb.ts",
  locale: "i18n/locale.ts",
  errors: "i18n/errors.ts",
};

/** Ops whose answer depends on the process's TZ; these run once per zone. */
export const LOCAL_TIME_OPS = new Set([
  "energyBuckets.startOfYearSec",
  "energyBuckets.uptimeCalendarStartSec",
  "energyBuckets.minuteRetentionStartSec",
  "energyBuckets.monthKeyOf",
  "energyBuckets.foldMinutesToMonths",
  "energySummary.groupKeyOf",
  "energySummary.groupKeysInRange",
  "energySummary.nextGroupKey",
  "energySummary.energyRangeBounds",
  "energySummary.summarizeEnergy",
  "latencyBuckets.latencyMonthKeyOf",
  "latencyBuckets.latencyYearStartSec",
  "latencyBuckets.foldLatencyMinutesToMonths",
  "latencySummary.summarizeLatency",
  "dataMeter.periodBounds",
  "dataMeter.evaluateMeters",
  "dataMeter.createRule",
  "dataMeter.upsertRule",
  "dataMeter.restartCycle",
  "schedule.scheduleGoverns",
  "schedule.blockedAt",
  "schedule.scheduleSegment",
  "deviceGroup.projectGroupRules",
  "clientTotals.ClientTotalsCore",
]);

const NEEDS_T = "takes an i18next `t`, which cannot cross the protocol";
const NEEDS_CALLBACK = "takes a callback, which cannot cross the protocol";
const NEEDS_CODEC = "takes a codec and a gateway callback, which cannot cross the protocol";

/** Every exported function or class with no op, and why. A run fails if the
 *  original exports one that is neither here nor given a case. */
export const UNCOVERED: Record<string, string> = {
  "telemetry.outageEventMeta": NEEDS_T,
  "telemetry.outageEventLabel": NEEDS_T,
  "alertNotification.notificationsOnConfirmation": NEEDS_T,
  "alertNotification.describeTransition": NEEDS_T,
  "errors.errorText": NEEDS_T,
  "errors.LocalizedError": "an error type; only whether a call fails is compared",
  "resources.createI18n": "builds an i18next instance",
  "clientHistory.resolveRows": NEEDS_CALLBACK,
  "dataMeter.resolveRuleKeys": NEEDS_CALLBACK,
  "deviceGroup.resolveGroupMembers": NEEDS_CALLBACK,
  "deviceGroup.newGroupId": "random by design",
  "routerConfigUpdate.readRouterWifiConfig": NEEDS_CODEC,
  "routerConfigUpdate.readRouterConfigContext": NEEDS_CODEC,
  "routerClientUpdate.readRouterClients": NEEDS_CODEC,
  "routerClientUpdate.prepareRouterClientUpdate": NEEDS_CODEC,
  "dishConfigUpdate.prepareDishConfigUpdate": "takes a live DishClient instance",
  "routerEndpoint.createRouterOrigins": NEEDS_CALLBACK,
  "routerEndpoint.routerFailureKind": "takes a thrown JavaScript error object",
  "routerDial.dialRouter": "opens a socket to the address it is given, under an AbortSignal",
  "hostNetworkIdentity.localNetworkIdentity": "reads this machine's network interfaces",
  "hostNetworkIdentity.ownAddresses": "reads this machine's network interfaces",
  "grpcWeb.GrpcWebError": "an error type; compared through grpcStatus",
  "grpcWeb.grpcWebUnaryCall": "takes a fetch; compared through grpcWeb.decodeReply and live.*",
  "dishClient.DishClient": "compared through device.* and live.*",
  "routerEndpoint.expandIpv6": "re-export of ipAddress.expandIpv6",
};

/** DishClient's methods that go to a device, for live.<method>. */
export const LIVE_METHODS = [
  "getStatus",
  "getRouterStatus",
  "getHistory",
  "getWifiHistory",
  "getDeviceInfo",
  "getObstructionMap",
  "getLocation",
  "getWifiClients",
  "getRadioStats",
  "reboot",
  "factoryReset",
  "dishFactoryReset",
  "stow",
  "getConfig",
  "getDiagnostics",
  "clearObstructionMap",
  "getWifiConfig",
] as const;

/** Request fields that must never reach a device. */
export const FORBIDDEN_FIELD = 1009;

export const TIME_ZONES = [
  "UTC",
  "America/New_York",
  "Europe/London",
  "Asia/Kolkata", // no DST, half-hour offset
  "Australia/Lord_Howe", // DST moves by half an hour
  "America/Santiago", // DST starts at midnight, so that midnight does not exist
  "Africa/Cairo", // likewise, and on a Friday
  "America/Sao_Paulo", // likewise until 2019, none since
  "America/Havana", // midnight comes twice when the clocks go back
];

/** Zone for everything else: far from UTC, so stray local time shows. */
export const GENERAL_ZONE = "America/New_York";
