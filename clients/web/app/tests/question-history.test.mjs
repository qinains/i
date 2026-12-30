import test from 'node:test';
import assert from 'node:assert/strict';
import {questionText,answerText,interruptedQuestion,questionToolEvent,questionSummary} from '../question-history.js';
import {renderMessage,projectWork} from '../render.js';
import {validateSession} from '../state/records.js';

test('questions survive serialization and work folding; labels remain plain text',t=>{
    const old=globalThis.document;
    t.after(()=>{if(old===undefined)delete globalThis.document;else globalThis.document=old;});
    globalThis.document={createElement:tag=>({
        tag,children:[],append(...items){this.children.push(...items);},
        set innerHTML(_){assert.fail('never parse a question as HTML');},
    })};
    const spec={question:'Which <b>mode</b>?',options:['plain','<img src=x>','3','4','5','6']};
    const question={type:'system',dialogue:'question',text:questionText(spec)};
    const answer={type:'user',dialogue:'answer',text:answerText(spec,{choice:1,text:'extra'})};
    const tool={type:'tool',step:2,text:'read',calls:[{id:'one',label:'read',arguments:'{}'}]};
    const record=validateSession(JSON.parse(JSON.stringify({
        id:'one',workspaceId:'fixture',revision:1,history:[],name:'test',status:'idle',
        connectionId:'',connectionIdentity:'',draft:'',transcript:[tool,question,tool,answer],
    })));
    const lines=projectWork(record.transcript);
    assert.equal(lines.length,4);
    assert.deepEqual(renderMessage(lines[1]).children.map(el=>el.textContent),
        ['? Which <b>mode</b>?','A. plain','B. <img src=x>','C. 3','D. 4','E. 5','F. 6']);
    assert.deepEqual(renderMessage(lines[3]).children.map(el=>el.textContent),
        ['↪ Re: Which <b>mode</b>?','<img src=x> · extra']);
    assert.equal(answerText(spec,{skip:true},'已跳过'),'↪ Re: Which <b>mode</b>?\n已跳过');
});

test('reload reconstructs an interrupted question only if its display was not checkpointed',()=>{
    const spec={question:'Which?',options:['A','Secret']},sanitize=text=>text.replace('Secret','[redacted]');
    const saved={type:'system',dialogue:'question',text:'? Which?\nA. A\nB. [redacted]'};
    for(const rows of [[],[saved]]){
        interruptedQuestion(rows,spec,sanitize);
        assert.deepEqual(rows,[saved,{type:'system',text:'[No answer saved. Reply in a new message.]'}]);
    }
    const rows=[];
    interruptedQuestion(rows,null,sanitize);
    assert.deepEqual(rows,[]);
});

test('question calls and raw results stay out of generic tool history',()=>{
    for(const type of ['tool','tool_result'])for(const name of ['ask_user','ask_user_async'])
        assert.equal(questionToolEvent({type,name,text:'{"choice":1}'}),true);
    assert.equal(questionToolEvent({type:'tool_result',name:'read'}),false);
    assert.equal(questionToolEvent({type:'assistant',name:'ask_user'}),false);
});

test('question review keeps repeated prompts distinct and bounds closed history',()=>{
    const prompts=Array.from({length:25},(_,id)=>({dialogue:'question',dialogueKey:String(id),text:'? Same?'}));
    const replies=[{dialogue:'answer',dialogueKey:'24',text:'↪ Re: Same?\nChosen'},
        {dialogue:'answer',dialogueKey:'22',text:'↪ Re: Same?\nSkipped',skipped:true}];
    const rows=questionSummary([...prompts,...replies],new Set(['21'])).split('\n');
    assert.equal(rows.length,20);
    assert.deepEqual(rows.slice(0,4),['[Answered] Same? · Chosen','[Closed] Same?','[Skipped] Same?','[Pending] Same?']);
    assert.match(questionSummary([{dialogue:'question',text:'? Legacy'}],new Set()),/History/);
    assert.match(questionSummary([],new Set()),/No questions/);
});
