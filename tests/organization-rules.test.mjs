import {test} from "node:test";
import assert from "node:assert/strict";
import {defaultRules,encodeRules,newRule,parseRules,ruleStorageKey} from "../src/organization-rules.ts";
test("per-library rules round trip without mixing libraries",()=>{
  const rules=defaultRules();
  rules.custom.push({...newRule([]),format:"EPUB",destination:"Literatura"});
  assert.deepEqual(parseRules(encodeRules(rules)),rules);
  assert.notEqual(ruleStorageKey("/library-a"),ruleStorageKey("/library-b"));
  assert.deepEqual(parseRules(null),defaultRules());
});
test("invalid and oversized persisted rules are rejected",()=>{
  for(const value of ["{","{}",JSON.stringify({version:2,rules:defaultRules()}),JSON.stringify({version:1,rules:{...defaultRules(),custom:[{}]}})," ".repeat(65537)])assert.throws(()=>parseRules(value));
});
test("new rule names do not duplicate existing names",()=>{
  assert.equal(newRule([{...newRule([]),name:"REGRA 1"}]).name,"Regra 2");
});


test("native rules take precedence without reading stale legacy storage",async()=>{
  const {resolveStoredRules,defaultRules,encodeRules}=await import("../src/organization-rules.ts");
  const rules={...defaultRules(),format:"PDF",destination:"A"};
  const native={rules,revision:"abc"};
  assert.deepEqual(resolveStoredRules(native,()=>{throw new Error("legacy unavailable");}),{...native,legacy:false});
  assert.deepEqual(resolveStoredRules(null,()=>encodeRules(rules)),{rules,revision:null,legacy:true});
  assert.deepEqual(resolveStoredRules(null,()=>null),{rules:defaultRules(),revision:null,legacy:false});
  assert.throws(()=>resolveStoredRules(null,()=>"corrupt"));
});
