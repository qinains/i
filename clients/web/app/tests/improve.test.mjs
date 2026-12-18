import {test} from 'node:test';
import assert from 'node:assert/strict';
import {editRequest,editedText,validDraft} from '../improve.js';

test('editing sends a separate model request with no transcript, tools or session identity',()=>{
    for(const protocol of ['openai','anthropic','responses']){
        const config={protocol,model:'normal',history:['private'],tools:['shell'],previous_response_id:'private'};
        const body=editRequest(config,'advanced','edit','draft');
        assert.equal(body.model,'advanced');
        assert.equal(config.model,'normal');
        assert.equal((body.input??body.messages).at(-1).content,'draft');
        assert.doesNotMatch(JSON.stringify(body),/private|shell|history|tools/u);
    }
});
test('unfinished, command-like or attachment-changing edits cannot be applied',()=>{
    assert.throws(()=>editedText({choices:[{finish_reason:'length'}]}));
    assert.equal(validDraft('!ls','test'),false);
    assert.equal(validDraft('answer','[Image #1]'),false);
    assert.equal(validDraft('[Image #1] answer','[Image #1]'),true);
    assert.equal(editedText({status:'completed',output:[{type:'message',content:[{type:'output_text',text:'ok'}]}]}),'ok');
});
