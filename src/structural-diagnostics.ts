export type StructuralStatus="clear"|"active"|"fenceInvalid"|"fenceMissing"|"rootUnavailable"|"rootIdentityMismatch"|"journalMissing"|"journalIncomplete"|"journalInvalid"|"journalMismatch"|"prepared"|"pending"|"terminal"|"unavailable";
export type JournalState={kind:"applying";completed:number;inFlight:number|null}|{kind:"rollingBack";remaining:number;inFlight:number|null}|{kind:"committed"|"rolledBack"};
export type StructuralDiagnostic={status:StructuralStatus;root:string|null;queueBlocked:boolean;journalState:JournalState|null};
const messages:Record<StructuralStatus,[string,string]>={
 clear:["Nenhuma reorganização pendente","Não foi encontrado marcador de recuperação nem journal pendente no escopo consultado."],
 active:["Reorganização em andamento","A fila está reservada. Atualize o diagnóstico após a operação."],
 fenceInvalid:["Marcador inválido ou ilegível","O marcador de recuperação não pôde ser validado. Não remova arquivos de recuperação manualmente."],
 fenceMissing:["Bloqueio sem marcador verificável","O coordenador indica um bloqueio, mas não há marcador persistido verificável."],
 rootUnavailable:["Biblioteca indisponível","Verifique se a unidade ou pasta original está acessível e atualize o diagnóstico."],
 rootIdentityMismatch:["Identidade da biblioteca divergente","A pasta atual não corresponde à raiz registrada ou sua identidade física não pôde ser confirmada."],
 journalMissing:["Journal não encontrado","O marcador existe, mas não há journal verificável. Isso não comprova que a operação foi cancelada."],
 journalIncomplete:["Preparação incompleta","Não foi encontrado o registro inicial do journal. A preparação pode ter sido interrompida; não é seguro liberar o bloqueio."],
 journalInvalid:["Journal inválido ou ilegível","Os checkpoints ou snapshots não puderam ser validados."],
 journalMismatch:["Journal incompatível","A revisão do journal não corresponde ao marcador de recuperação."],
 prepared:["Preparação sem etapa iniciada","O histórico indica que nenhuma etapa começou. O cancelamento ainda requer validação das referências."],
 pending:["Recuperação pendente","A operação iniciou etapas ou compensações. É necessário verificar seu estado antes de continuar."],
 terminal:["Journal terminal","O journal registra conclusão ou reversão. Isso não garante que todos os recursos estejam íntegros."],
 unavailable:["Diagnóstico indisponível","Não foi possível confirmar o estado do coordenador ou do registro de downloads."]
};
export function structuralDiagnosticMessage(status:StructuralStatus):[string,string]{
 return messages[status]??messages.unavailable;
}
export function journalProgress(state:JournalState|null):string{
 if(!state)return "";
 switch(state.kind){
 case "applying":return state.completed+" etapas registradas"+(state.inFlight!==null?" · etapa "+(state.inFlight+1)+" em andamento":"");
 case "rollingBack":return state.remaining+" etapas a compensar"+(state.inFlight!==null?" · etapa "+(state.inFlight+1)+" em andamento":"");
 case "committed":return "Conclusão registrada";
 case "rolledBack":return "Reversão registrada";
 default:return "";
 }
}
