import test from "node:test";
import assert from "node:assert/strict";
import {structuralDiagnosticMessage,journalProgress} from "../src/structural-diagnostics.ts";
test("diagnostic states distinguish missing, corrupt, prepared and terminal records",()=>{
  assert.match(structuralDiagnosticMessage("journalMissing")[1],/não comprova/);
  assert.match(structuralDiagnosticMessage("journalIncomplete")[1],/não é seguro/);
  assert.match(structuralDiagnosticMessage("prepared")[1],/ainda requer/);
  assert.match(structuralDiagnosticMessage("terminal")[1],/não garante/);
  assert.equal(structuralDiagnosticMessage("unknown")[0],"Diagnóstico indisponível");
});
test("journal progress reports phase and in-flight index without claiming completion",()=>{
  assert.equal(journalProgress({kind:"applying",completed:0,inFlight:0}),"0 etapas registradas · etapa 1 em andamento");
  assert.equal(journalProgress({kind:"rollingBack",remaining:2,inFlight:null}),"2 etapas a compensar");
  assert.equal(journalProgress({kind:"rolledBack"}),"Reversão registrada");
  assert.equal(journalProgress(null),"");
});
