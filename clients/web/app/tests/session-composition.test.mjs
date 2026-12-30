import assert from 'node:assert/strict';
import {test} from 'node:test';
import {Context} from '../plugins/vendor/cordis.js';
import {SessionController} from '../sessions.js';
import {harnessEvent,holdMessage} from '../event-inbox.js';

const record=id=>({id,workspaceId:'default',history:[{role:'system',content:'keep'}],connectionId:'a',connectionIdentity:''});
const config=model=>({base_url:'https://example.invalid/v1',model,protocol:'openai',transport:'direct'});

test('only the exact user receipt can take over a held draft, and an aborted checkpoint keeps it recoverable',async()=>{
    const context=new Context(),session=record('lease'),original=session.history;
    let checkpoint,fail=true;
    const Agent={create_workspace:async(_id,_event,_approve,_download,save)=>{
        checkpoint=save;
        return {import_history(){},cancel(){},async close(){},free(){}};
    }};
    const controller=new SessionController(Agent,{commitSession:async row=>{
        assert.equal(row.admission,undefined);
        if(fail)throw Error('aborted save');
        return 2;
    }},{},context);
    await controller.agent(session);
    const admission=harnessEvent(session,'turn','user_message');
    holdMessage(session,admission,{id:'turn',visible:'same text',blocks:[]},false);
    const input={role:'user',_i_admission_id:admission.event_id,content:'same text'};
    await assert.rejects(checkpoint({history:[...original,{...input,_i_admission_id:'other'}]}),/identity mismatch/);
    assert.equal(session.history,original);
    await assert.rejects(checkpoint({history:[...original,input]}),/aborted save/);
    assert.equal(session.history,original);
    assert.equal(session.admission.eventId,admission.event_id);
    assert.equal(admission.status,'admitting');
    fail=false;
    await checkpoint({history:[...original,input]});
    assert.equal(session.admission,undefined);
    assert.equal(admission.status,'applied');
    assert.equal(session.history.at(-1),input);
    await controller.shutdown();await context.fiber.dispose();
});

test('upstream root owns the actual session adapter, not only controller metadata',async()=>{
    const context=new Context(),events=[];
    const Agent={create_workspace:async()=>({import_history(){},cancel(){},async close(){events.push('close');},free(){events.push('free');}})};
    const controller=new SessionController(Agent,{}, {},context);
    await controller.agent(record('a'));
    await context.fiber.dispose();
    assert.deepEqual(events,['close','free']);
    assert.equal(controller.agents.size,0);
    await assert.rejects(controller.agent(record('a')),/closing|disposed/u);
});

test('ancestor disposal drains and frees a late acquired adapter without publishing it',async()=>{
    const context=new Context(),ready=Promise.withResolvers(),entered=Promise.withResolvers(),events=[];
    const Agent={create_workspace:()=>{entered.resolve();return ready.promise;}};
    const controller=new SessionController(Agent,{}, {},context);
    const starting=controller.agent(record('late'));
    await entered.promise;
    const closing=context.fiber.dispose();
    ready.resolve({import_history(){events.push('import');},cancel(){},async close(){events.push('close');},free(){events.push('free');}});
    await assert.rejects(starting,/closing|disposed/u);
    await closing;
    assert.deepEqual(events,['close','free']);
    assert.equal(controller.agents.size,0);
});

test('model replacement cancels and drains an old run before acquiring the replacement adapter',async()=>{
    const context=new Context(),entered=Promise.withResolvers(),cancelled=Promise.withResolvers(),checkpoint=Promise.withResolvers();
    const events=[];let created=0;
    const Agent={create_workspace:async()=>{
        const id=++created;let running;
        return {import_history(){},configure(){if(running)throw new Error('busy');},
            run(){running=(async()=>{entered.resolve();await checkpoint.promise;events.push(`checkpoint:${id}`);})();return running;},
            cancel(){if(running)cancelled.resolve();},
            async close(){this.cancel();await running;events.push(`close:${id}`);},free(){events.push(`free:${id}`);}};
    }};
    const controller=new SessionController(Agent,{}, {},context),session=record('run');
    const old=await controller.configure(session,config('first'),'a');
    const running=old.run('task');await entered.promise;
    const replacing=controller.configure(session,config('second'),'a');
    replacing.catch(()=>{});
    await cancelled.promise;
    assert.equal(created,1);
    await assert.rejects(old.run('stale'),/closing|retired/u);
    checkpoint.resolve();await running;
    const next=await replacing;
    assert.notEqual(next,old);assert.equal(created,2);
    assert.deepEqual(events,['checkpoint:1','close:1','free:1']);
    await controller.shutdown();await context.fiber.dispose();
});

test('optional questions and live replies cannot be sent through a retired adapter',async()=>{
    const context=new Context(),calls=[];
    const Agent={create_workspace:async()=>({import_history(){},configure(){},cancel(){},async close(){},free(){},
        set_async_question_handler(handler){calls.push(handler);},
        answer_async(...args){calls.push(args);return true;},
        inject_input(...args){calls.push(args);return true;}})};
    const controller=new SessionController(Agent,{},{},context),session=record('questions');
    const old=await controller.configure(session,config('first'),'a');
    const ask=()=>true;
    old.set_async_question_handler(ask);
    assert.equal(old.answer_async(1,'id','{"skip":true}'),true);
    assert.equal(old.inject_input(1,'read only',true),true);
    old.set_async_question_handler();
    await controller.configure(session,config('second'),'a');
    assert.throws(()=>old.set_async_question_handler(ask),/closing|retired/);
    assert.throws(()=>old.answer_async(1,'id','{}'),/closing|retired/);
    assert.throws(()=>old.inject_input(1,'stale',false),/closing|retired/);
    assert.deepEqual(calls,[ask,[1,'id','{"skip":true}'],[1,'read only',true],undefined]);
    await controller.shutdown();await context.fiber.dispose();
});

test('session disposal drains asynchronous workspace calls before releasing their adapter',async()=>{
    const context=new Context(),entered=Promise.withResolvers(),release=Promise.withResolvers(),events=[];
    const Agent={create_workspace:async()=>({import_history(){},cancel(){},
        async upload(){entered.resolve();await release.promise;events.push('upload');},
        async close(){events.push('close');},free(){events.push('free');}})};
    const controller=new SessionController(Agent,{},{},context),agent=await controller.agent(record('upload'));
    const upload=agent.upload('file',new Uint8Array());await entered.promise;
    const closing=controller.close('upload');
    await new Promise(setImmediate);assert.deepEqual(events,[]);
    release.resolve();await upload;await closing;await context.fiber.dispose();
    assert.deepEqual(events,['upload','close','free']);
});

test('immediate model withdrawal cannot admit a queued old run',async()=>{
    const context=new Context();let runs=0;
    const Agent={create_workspace:async()=>({import_history(){},configure(){},cancel(){},run(){runs++;},async close(){},free(){}})};
    const controller=new SessionController(Agent,{},{},context),session=record('queued');
    const old=await controller.configure(session,config('first'),'a');
    const running=old.run('queued');
    const replacing=controller.configure(session,config('second'),'a');
    await assert.rejects(running,/closing|retired/u);await replacing;
    assert.equal(runs,0);await controller.shutdown();await context.fiber.dispose();
});

test('a superseded configure caller cannot publish the latest adapter under an older identity',async()=>{
    const context=new Context(),entered=Promise.withResolvers(),release=Promise.withResolvers(),models=[];let created=0;
    const Agent={create_workspace:async()=>{
        const id=++created;
        return {import_history(){},configure(value){models.push(JSON.parse(value).model);},cancel(){},async close(){if(id===1){entered.resolve();await release.promise;}},free(){}};
    }};
    const controller=new SessionController(Agent,{},{},context),session=record('concurrent');
    await controller.configure(session,config('first'),'a');
    const second=controller.configure(session,config('second'),'a');second.catch(()=>{});
    await entered.promise;
    const third=controller.configure(session,config('third'),'a');
    release.resolve();
    await assert.rejects(second,/superseded/u);await third;
    assert.equal(models.at(-1),'third');assert.equal(session.connectionIdentity,JSON.stringify(['https://example.invalid/v1/chat/completions','third','openai','direct']));
    await controller.shutdown();await context.fiber.dispose();
});
