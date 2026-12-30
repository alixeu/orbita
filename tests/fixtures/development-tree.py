#!/usr/bin/env python3
import json,sys,os,uuid,pathlib
if '--version' in sys.argv: print('1.6.1'); sys.exit()
def emit(**data): print(json.dumps(data),flush=True)
ctx=json.load(open(os.environ['ORBITA_CONTEXT']))
if '--no-session' in sys.argv:
    assert ctx['model']=='fixture/offline' and '--offline' in sys.argv and '--no-tools' in sys.argv
    assert pathlib.Path(ctx['session_file']).read_text().strip()
    emit(type='orbita_sample',model=ctx['model'],stopReason='stop',text=json.dumps({'passed':True}),usage={'input':2})
    sys.exit()
assert not {'workflow_visible_tools', 'file_access', 'write_paths', 'direct_guard'} & ctx.keys()
assert {'read', 'write', 'edit', 'bash', 'grep', 'find', 'ls', 'codemode'} <= set(sys.argv[sys.argv.index('--tools') + 1].split(','))
ops={op['name']:op['parameters'] for op in ctx['operations']}
path=pathlib.Path(sys.argv[sys.argv.index('--session')+1]); path.touch()
history=[json.loads(row) for row in path.read_text().splitlines()]
sid=history[0]['id'] if history else str(uuid.uuid4())
batch=[]
def call(name,**args):
    cid=str(uuid.uuid4()); assert name in ops,name
    emit(type='tool_execution_start',toolCallId=cid,toolName=name,args=args)
    action=dict(name=name,args=args)
    if name=='delegate_task':
        batch.append(dict(type='toolCall',name=name,id=cid,arguments=args))
        emit(type='extension_ui_request',id=cid,method='input',title='orbita:orch:'+ctx['token'],
             placeholder=json.dumps(dict(action,call_id=cid)))
        reply=json.loads(sys.stdin.readline())
        assert reply['id']==cid,reply
        result=json.loads(reply['value'])
        assert result.get('status')=='staged' and not result['recorded'] and result['should_yield'],result
        action['delegation']={key:result[key] for key in ('task_id','thread_id','mode')}
    emit(type='tool_execution_end',toolCallId=cid,toolName=name,isError=False,result={'details':{'token':ctx['token'],'dispatch':name=='delegate_task','operation':action}})
for raw in sys.stdin:
    frame=json.loads(raw); key=frame.get('id')
    state={'sessionFile':str(path),'sessionId':sid,'thinkingLevel':sys.argv[sys.argv.index('--thinking')+1] if '--thinking' in sys.argv else 'medium','model':{'provider':'fixture','id':'offline'}}
    data={'get_state':state,'get_commands':{'commands':[{'name':'orbita-protocol','source':'extension'}]},'get_available_thinking_levels':{'levels':['low','medium','high','max']}}.get(key,{'disposition':'started'})
    emit(type='response',id=key,success=True,data=data)
    if key!='prompt': continue
    emit(type='agent_start'); prompt=frame['message']
    names=['Release all outputs','Build the pipeline','Prepare the inputs','Write alpha','Write beta','Write gamma','Write delta']
    # Continuations can omit the original assignment from the new prompt.
    messages=[row['message']['content'] for row in history if row.get('message',{}).get('role')=='user']
    job=next((min((text.index(n),n) for n in names if n in text)[1]
              for text in messages+[prompt] if any(n in text for n in names)),None)
    if 'approve_review' in ops:
        for goal in ops.get('review_acceptance',{}).get('properties',{}).get('id',{}).get('enum',[]):
            call('review_acceptance',id=goal,state='verified',check='unit',summary='All required values present',counterexample='Missing previous file',delivery='outputs')
        call('approve_review')
    elif 'save_progress' in ops:
        assert job in names[3:],job
        n=names.index(job)-3
        for p in names[3:3+n]: assert pathlib.Path(p[6:]+'.txt').read_text()==p+'\n'
        pathlib.Path(job[6:]+'.txt').write_text(job+'\n')
    elif job in names[:3]:
        i=names.index(job); props=ops['delegate_task']['properties']
        assert 'implementer' in props['role']['enum'] and 'wait' in props['mode']['enum']
        for task,outputs in [(names[i+1],names[3:6-i]), (names[6-i],[names[6-i]])]:
            call('delegate_task', task=task, role='implementer', mode='wait',
                 references=[{'path':n[6:]+'.txt'} for n in outputs])
    else:
        assert job in names[3:],job
        assert ('delegate_task' in ops)==(job in ['Write gamma','Write delta']),job
    if batch: emit(type='turn_end',message={'role':'assistant','stopReason':'toolUse','content':batch})
    message={'role':'assistant','provider':'fixture','model':'offline','stopReason':'stop','content':[{'type':'text','text':'Checked the ordered outputs against unit results.'}],'usage':{'input':12,'output':6,'totalTokens':18}}
    with path.open('a') as recording:
        if not path.stat().st_size: print(json.dumps(dict(type='session',version=3,id=sid,cwd=os.getcwd())),file=recording)
        turn=uuid.uuid4().hex
        parent=history[-1]['id'] if history else None
        print(json.dumps(dict(type='message',id=turn,parentId=parent,message={'role':'user','content':prompt})),file=recording)
        print(json.dumps(dict(type='message',id=uuid.uuid4().hex,parentId=turn,message=message)),file=recording)
    emit(type='message_end',message=message)
    emit(type='agent_settled',aborted=False);sys.exit()
