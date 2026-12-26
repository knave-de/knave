#!/usr/bin/env python3
"""Export disposable system services for the Quick Settings desktop smoke test."""
from gi.repository import Gio as G, GLib as L
import os
import sys
from pathlib import Path

fixture = Path(sys.argv[1])
media_only = '--media' in sys.argv[2:]

bus = G.DBusConnection.new_for_address_sync(os.environ['DBUS_SESSION_BUS_ADDRESS' if media_only else 'DBUS_SYSTEM_BUS_ADDRESS'], G.DBusConnectionFlags.AUTHENTICATION_CLIENT | G.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
def claim(name):
    bus.call_sync('org.freedesktop.DBus','/org/freedesktop/DBus','org.freedesktop.DBus','RequestName',L.Variant('(su)',(name,0)),None,G.DBusCallFlags.NONE,3000,None)
def expose(path, name, props=None, methods=None):
    props = props or {}
    methods = methods or {}
    xml = f'<node><interface name="{name}">'
    for key, value in props.items():
        xml += f'<property name="{key}" type="{value.get_type_string()}" access="readwrite"/>'
    for key, (inputs, outputs, _) in methods.items():
        xml += f'<method name="{key}">' + ''.join(f'<arg type="{arg}" direction="{direction}"/>' for direction, args in [('in', inputs), ('out', outputs)] for arg in args) + '</method>'
    iface = G.DBusNodeInfo.new_for_xml(xml+'</interface></node>').interfaces[0]
    def call(_c,_s,_p,_i,m,args,inv):
        try:
            _, out, fn = methods[m]
            if isinstance(fn, Deferred):
                fn.handler(_s, inv, *args.unpack())
                return
            result = fn(*args.unpack())
            inv.return_value(L.Variant('('+''.join(out)+')', result or ()))
        except Exception as e:
            inv.return_dbus_error('org.example.Test.Error', str(e))
    def get(_c,_s,_p,_i,key):
        return props[key]
    def set_value(_c,_s,_p,_i,key,value):
        props[key] = value
        bus.emit_signal(None,path,'org.freedesktop.DBus.Properties','PropertiesChanged',L.Variant('(sa{sv}as)',(name,{key:value},[])))
        return True
    bus.register_object(path,iface,call,get,set_value)
    return props
class Deferred:
    def __init__(self, handler):
        self.handler = handler

V=L.Variant
if media_only:
    for player, title, artist, status in [('Studio', 'Night Drive', 'Studio Quartet', 'Playing')]:
        media_path='/org/mpris/MediaPlayer2'
        claim('org.mpris.MediaPlayer2.'+player)
        expose(media_path, 'org.mpris.MediaPlayer2',
               {'Identity':V('s',player)})
        def play_pause():
            playing=media['PlaybackStatus'].unpack()=='Playing'
            media['PlaybackStatus']=V('s','Paused' if playing else 'Playing')
        def next_track():
            media['Metadata']=V('a{sv}',{'xesam:title':V('s','Second Track'),'xesam:artist':V('as',[artist])})
        media=expose(media_path,'org.mpris.MediaPlayer2.Player',{
            'PlaybackStatus':V('s',status),
            'Metadata':V('a{sv}',{'xesam:title':V('s',title),'xesam:artist':V('as',[artist])}),
            **{capability:V('b',True) for capability in ('CanControl','CanPlay','CanPause','CanGoNext','CanGoPrevious')},
        },{'PlayPause':([],[],play_pause),'Next':([],[],next_track),'Previous':([],[],lambda:None)})
    (fixture/'media-ready').touch()
    L.MainLoop().run()
    sys.exit(0)

upower='org.freedesktop.UPower'
battery_path='/org/freedesktop/UPower/devices/DisplayDevice'
claim(upower)
expose('/org/freedesktop/UPower',upower,None,{
    'GetDisplayDevice':([],['o'],lambda:(battery_path,)),
    'EnumerateDevices':([],['ao'],lambda:([battery_path],)),
})
native_name=next((device.name for device in Path('/sys/class/power_supply').glob('*')
                  if (device/'type').read_text().strip()=='Battery'),'BAT0')
expose(battery_path,upower+'.Device',{
    'NativePath':V('s',native_name),'Type':V('u',2),'PowerSupply':V('b',True),
    'IsPresent':V('b',True),'Percentage':V('d',72.0),'State':V('u',2),
    'ChargeThresholdSupported':V('b',False),'ChargeThresholdEnabled':V('b',False),
})
if '--battery' in sys.argv[2:]:
    L.MainLoop().run()
    sys.exit(0)

nm='org.freedesktop.NetworkManager'
root='/org/freedesktop/NetworkManager'
dev=root+'/Devices/1'
ethernet=root+'/Devices/2'
wired_active=root+'/ActiveConnection/2'
wired_saved=root+'/Settings/2'
active=root+'/ActiveConnection/1'
ap1=root+'/AccessPoint/1'
ap2=root+'/AccessPoint/2'
saved=root+'/Settings/1'
uuid='22222222-2222-2222-2222-222222222222'
wired_uuid='11111111-1111-1111-1111-111111111111'
def set_active(path, enabled):
    paths = nmprops['ActiveConnections'].unpack()
    if enabled and path not in paths:
        paths.append(path)
    if not enabled and path in paths:
        paths.remove(path)
    nmprops['ActiveConnections'] = V('ao', paths)

def activate(connection, *_):
    if connection == wired_saved:
        set_active(wired_active, True)
        return (wired_active,)
    set_active(active, True)
    active_props['Id'] = V('s', 'Home')
    wifi['ActiveAccessPoint'] = V('o', ap1)
    return (active,)

wifi_agents=set()
security='802-11-wireless-security'
def register_wifi_agent(sender, invocation, _identifier):
    wifi_agents.add(sender)
    invocation.return_value(V('()',()))

def unregister_wifi_agent(sender, invocation):
    wifi_agents.discard(sender)
    invocation.return_value(V('()',()))

def activate_saved(sender, invocation, connection, device, specific):
    result=activate(connection,device,specific)
    if connection != saved or sender not in wifi_agents:
        invocation.return_value(V('(o)',result))
        return
    active_props['State']=V('u',1)
    invocation.return_value(V('(o)',result))
    def received(connection, result):
        try:
            secrets=connection.call_finish(result).unpack()[0]
            assert secrets[security]['psk']=='fixture-password'
            active_props['State']=V('u',2)
        except (AssertionError,L.Error):
            active_props['State']=V('u',4)
            disconnect()
        bus.emit_signal(None,active,'org.freedesktop.DBus.Properties','PropertiesChanged',
                        V('(sa{sv}as)',(nm+'.Connection.Active',{'State':active_props['State']},[])))
    settings={
        'connection':{'uuid':V('s',uuid)},
        security:{'key-mgmt':V('s','wpa-psk')},
    }
    bus.call(sender,root+'/SecretAgent',nm+'.SecretAgent','GetSecrets',
             V('(a{sa{sv}}osasu)',(settings,saved,security,['psk'],1)),
             None,G.DBusCallFlags.NONE,30000,None,received)

def connect_open(_settings,_device,ap):
    activate(saved)
    wifi['ActiveAccessPoint']=V('o',ap)
    active_props['Id']=V('s','Studio Guest')
    return (saved, active)
def disconnect():
    set_active(active, False)
    wifi['ActiveAccessPoint']=V('o','/')
def forget():
    connections.remove(saved)
connections=[saved, wired_saved]
claim(nm)
nmprops=expose(root,nm,{'WirelessEnabled':V('b',True),'WwanEnabled':V('b',False),'ActiveConnections':V('ao',[active,wired_active])},{
 'GetDevices':([],['ao'],lambda:([dev,ethernet],)), 'ActivateConnection':(['o','o','o'],['o'],Deferred(activate_saved)),
 'GetDeviceByIpIface':(['s'],['o'],lambda _:(ethernet,)),
 'AddAndActivateConnection':(['a{sa{sv}}','o','o'],['o','o'],connect_open),
})
expose(root+'/AgentManager',nm+'.AgentManager',None,{
    'Register':(['s'],[],Deferred(register_wifi_agent)),
    'Unregister':([],[],Deferred(unregister_wifi_agent)),
})
expose(dev,nm+'.Device',{'DeviceType':V('u',2)}, {'Disconnect':([],[],disconnect)})
expose(ethernet,nm+'.Device',{'DeviceType':V('u',1),'Interface':V('s','enpTest')},{
    'Disconnect':([],[],lambda:set_active(wired_active, False)),
})
expose(wired_active,nm+'.Connection.Active',{'State':V('u',2),'Type':V('s','802-3-ethernet'),'Devices':V('ao',[ethernet])})
wifi=expose(dev,nm+'.Device.Wireless',{'ActiveAccessPoint':V('o',ap1)},{
 'GetAccessPoints':([],['ao'],lambda:([ap1,ap2],)),
 'RequestScan':(['a{sv}'],[],lambda _:((fixture / 'wifi-scan').touch() and ())),
})
active_props=expose(active,nm+'.Connection.Active',{'State':V('u',2),'Type':V('s','802-11-wireless'),'Id':V('s','Home')})
for path, name, signal, flags in [(ap1,'Home',92,1),(ap2,'Studio Guest',74,0)]:
    expose(path,nm+'.AccessPoint',{'Ssid':V('ay',name.encode()),'Strength':V('y',signal),'Flags':V('u',flags),'WpaFlags':V('u',0),'RsnFlags':V('u',256 if flags else 0)})
expose(root+'/Settings',nm+'.Settings',None,{
 'ListConnections':([],['ao'],lambda:(connections,)),
 'GetConnectionByUuid':(['s'],['o'],lambda ident:((wired_saved if ident == wired_uuid else saved),)),
})
expose(saved,nm+'.Settings.Connection',None,{
 'GetSettings':([],['a{sa{sv}}'],lambda:({'connection':{'id':V('s','Home'),'uuid':V('s',uuid),'type':V('s','802-11-wireless')}},)),
 'Delete':([],[],forget),
})
expose(wired_saved,nm+'.Settings.Connection',None,{
 'GetSettings':([],['a{sa{sv}}'],lambda:({'connection':{'id':V('s','Wired'),'uuid':V('s',wired_uuid),'type':V('s','802-3-ethernet')}},)),
})
blue='org.bluez'
adapter='/org/bluez/hci0'
headphones=adapter+'/dev_00_11_22_33_44_55'
speaker=adapter+'/dev_00_11_22_33_44_66'
claim(blue)
agents={}
def register_agent(sender, invocation, path, _capability):
    agents[sender]=path
    invocation.return_value(V('()',()))

def unregister_agent(sender, invocation, _path):
    agents.pop(sender,None)
    invocation.return_value(V('()',()))

expose('/org/bluez', blue+'.AgentManager1', None, {
    'RegisterAgent':(['o','s'],[],Deferred(register_agent)),
    'UnregisterAgent':(['o'],[],Deferred(unregister_agent)),
})

def request_pairing(sender, invocation, path, change):
    agent=agents[sender]
    def confirmed(connection, result):
        try:
            connection.call_finish(result)
            change('Paired',True)
            invocation.return_value(V('()',()))
        except L.Error as error:
            invocation.return_dbus_error('org.bluez.Error.AuthenticationRejected', str(error))
    bus.call(sender,agent,'org.bluez.Agent1','RequestConfirmation',V('(ou)',(path,419627)),
             None,G.DBusCallFlags.NONE,30000,None,confirmed)

adapter_props=expose(adapter,blue+'.Adapter1',{'Powered':V('b',True)},{
 'StartDiscovery':([],[],lambda:(fixture / 'bt-scan').touch()),
 'StopDiscovery':([],[],lambda:None),
 'RemoveDevice':(['o'],[],lambda path:devices.pop(path) and ()),
})
devices={}
for path,name,paired,bat in [(headphones,'Studio Headphones',True,78),(speaker,'Desk Speaker',False,0)]:
    def change(prop,val,path=path):
        devices[path][blue+'.Device1'][prop]=V('b',val)
    props=expose(path,blue+'.Device1',{'Adapter':V('o',adapter),'Alias':V('s',name),'Paired':V('b',paired),'Connected':V('b',False),'RSSI':V('n',-50)},{
      'Connect':([],[],lambda change=change:change('Connected',True)),
      'Disconnect':([],[],lambda change=change:change('Connected',False)),
      'Pair':([],[],Deferred(lambda sender, invocation, path=path, change=change:request_pairing(sender,invocation,path,change))),
    })
    devices[path]={blue+'.Device1':props}
    if bat: devices[path][blue+'.Battery1']={'Percentage':V('y',bat)}
expose('/','org.freedesktop.DBus.ObjectManager',None,{'GetManagedObjects':([],['a{oa{sa{sv}}}'],lambda:({adapter:{blue+'.Adapter1':adapter_props},**devices},))})
pp='org.freedesktop.UPower.PowerProfiles'
claim(pp)
expose('/org/freedesktop/UPower/PowerProfiles',pp,{'ActiveProfile':V('s','balanced'),'Profiles':V('aa{sv}',[{'Profile':V('s',p)} for p in ['power-saver','balanced','performance']])})
(fixture / 'ready').touch()
L.MainLoop().run()
