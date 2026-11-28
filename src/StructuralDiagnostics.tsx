import {useCallback,useEffect,useRef,useState} from "react";
import {invoke} from "@tauri-apps/api/core";
import {CircleAlert,RefreshCw,ShieldCheck,X} from "lucide-react";
import {journalProgress,structuralDiagnosticMessage,type StructuralDiagnostic} from "./structural-diagnostics";
import "./structural-diagnostics.css";

export function StructuralDiagnostics({root,onClose}:{root:string;onClose:()=>void}){
 const dialog=useRef<HTMLDialogElement>(null);
 const generation=useRef(0);
 const [result,setResult]=useState<StructuralDiagnostic|null>(null);
 const [busy,setBusy]=useState(true);
 const [error,setError]=useState("");
 const refresh=useCallback(async()=>{
   const current=++generation.current;
   setBusy(true);setError("");setResult(null);
   try{
     const value=await invoke<StructuralDiagnostic>("inspect_structural_status",{root:root||null});
     if(generation.current===current)setResult(value);
   }catch(failure){if(generation.current===current)setError(String(failure));}
   finally{if(generation.current===current)setBusy(false);}
 },[root]);
 useEffect(()=>{if(dialog.current&&!dialog.current.open)dialog.current.showModal();void refresh();return()=>{generation.current++;};},[refresh]);
 const message=result?structuralDiagnosticMessage(result.status):null;
 return <dialog ref={dialog} className="download-picker glass-panel structural-diagnostics" aria-labelledby="structural-diagnostic-title" onCancel={e=>{e.preventDefault();onClose();}}>
  <header className="download-picker-header"><div><h2 id="structural-diagnostic-title">Diagnóstico de recuperação</h2><p>Reorganizações da biblioteca</p></div><button className="icon-button" onClick={onClose} aria-label="Fechar"><X size={19}/></button></header>
  <div className="download-picker-body structural-diagnostic-body" aria-live="polite">
   {busy&&<p role="status">Verificando o estado registrado…</p>}
   {error&&<div className="warning" role="alert">{error}</div>}
   {result&&message&&<>
    <section className="structural-diagnostic-summary">
     {result.status==="clear"&&!result.queueBlocked?<ShieldCheck size={22}/>:<CircleAlert size={22}/>}
     <div><strong>{message[0]}</strong><p>{message[1]}</p></div>
    </section>
    <dl><dt>Fila de downloads</dt><dd>{result.queueBlocked?"Bloqueio ou indisponibilidade detectada":"Sem bloqueio estrutural detectado"}</dd>
    {result.root&&<><dt>Biblioteca consultada</dt><dd>{result.root}</dd></>}
    {result.journalState&&<><dt>Estado registrado</dt><dd>{journalProgress(result.journalState)}</dd></>}
    </dl>
   </>}
   <small>Somente leitura. Nenhum arquivo, checkpoint ou bloqueio é alterado.</small>
  </div>
  <footer className="download-picker-footer"><button className="button secondary" onClick={onClose}>Fechar</button><button className="button primary" disabled={busy} onClick={()=>void refresh()}><RefreshCw size={16}/> Atualizar</button></footer>
 </dialog>
}
