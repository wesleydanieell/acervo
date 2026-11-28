import {invoke} from "@tauri-apps/api/core";
import {resolveStoredRules,ruleStorageKey,type OrganizationRules,type StoredRules,type LoadedRules} from "./organization-rules";

export async function loadRules(root:string):Promise<LoadedRules>{
  const native=await invoke<StoredRules|null>("load_organization_rules",{root});
  return resolveStoredRules(native,()=>localStorage.getItem(ruleStorageKey(root)));
}
export async function saveRules(root:string,rules:OrganizationRules,expectedRevision:string|null):Promise<StoredRules>{
  // Keep the legacy value intact: never delete or overwrite the migration source.
  return invoke<StoredRules>("save_organization_rules",{root,rules,expectedRevision});
}
