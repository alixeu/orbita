#!/usr/bin/env python3
import json, sys, time
file = sys.argv[sys.argv.index('--session')+1]
def send(**frame): print(json.dumps(frame), flush=True)
def reply(**data): send(type='response', id=json.loads(input())['id'], success=True, data=data)
reply(sessionFile=file,sessionId=json.loads(open(file).readline())['id'],model=dict(provider='fixture',id='test'))
reply(commands=[dict(name='orbita-protocol',source='extension')])
reply(disposition='started')
for kind,delta in [('thinking_delta','private'),('text_delta','你好'),('text_delta','!')]:
    send(type='message_update',usage={},assistantMessageEvent=dict(type=kind,delta=delta))
time.sleep(15)
