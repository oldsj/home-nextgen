// Drives Apple's own HomeKit protocol code (CoreHAP, the private framework that Apple's home daemon
// uses) against a bridge on 127.0.0.1, and prints one JSON line per step.
//
// It is built for a simulator and never opens a home: the HomeKit framework refuses to make one
// without an Apple account, so this goes one layer lower. It searches for nothing on the network.
//
//   client <port> <setup code> <TXT record as JSON> <public key hex> <secret key hex>
#import <Foundation/Foundation.h>
#import <TargetConditionals.h>
#import <dlfcn.h>
#import <objc/runtime.h>
#if !TARGET_OS_SIMULATOR
#error Only ever build this for a simulator.
#endif

typedef void (^Done)(NSError *);
typedef void (^Answers)(NSArray *, NSError *);

// The parts of CoreHAP and HMFoundation this needs. They have no public headers.
@interface NSObject (CoreHAP)
- (id)initWithPairingKeyData:(NSData *)data;
- (id)initWithIdentifier:(NSString *)name publicKey:(id)pub privateKey:(id)secret;
- (id)initWithBonjourDeviceInfo:(NSDictionary *)info keyStore:(id)store browser:(id)browser discoveryMethod:(NSUInteger)how;
- (void)setDelegate:(id)delegate queue:(dispatch_queue_t)queue;
- (void)startPairingWithRequest:(id)request;
- (void)setPairingIdentity:(id)identity;
- (void)setRequiresUserConsent:(BOOL)yes;
- (BOOL)tryPairingPassword:(NSString *)code onboardingSetupPayloadString:(NSString *)payload error:(NSError **)error;
- (void)continuePairingAfterAuthPrompt;
- (void)discoverAccessories;
- (void)readCharacteristicValues:(NSArray *)what timeout:(double)seconds expiry:(id)expiry completionQueue:(dispatch_queue_t)queue completionHandler:(Answers)done;
- (void)writeCharacteristicValues:(NSArray *)what timeout:(double)seconds expiry:(id)expiry completionQueue:(dispatch_queue_t)queue completionHandler:(Answers)done;
- (void)enableEvents:(BOOL)on forCharacteristics:(NSArray *)what withCompletionHandler:(Answers)done queue:(dispatch_queue_t)queue;
- (void)listPairingsWithCompletionQueue:(dispatch_queue_t)queue completionHandler:(Answers)done;
- (BOOL)removePairingForCurrentControllerOnQueue:(dispatch_queue_t)queue completion:(Done)done;
+ (id)writeRequestTupleForCharacteristic:(id)what value:(id)value authorizationData:(id)auth timedWrite:(BOOL)timed responseValue:(BOOL)answer type:(NSUInteger)type;
- (NSArray *)accessories;
- (NSArray *)services;
- (NSArray *)characteristics;

- (NSNumber *)instanceID;
- (NSData *)data;
- (id)characteristic;
@end

static NSDate *began;
static dispatch_queue_t queue;

static NSString *describe(NSError *e) {
  if (!e) return nil;
  NSError *under = e.userInfo[NSUnderlyingErrorKey];
  return [NSString stringWithFormat:@"%@ %ld %@%@", e.domain, (long)e.code, e.userInfo[NSLocalizedDescriptionKey] ?: @"",
                   under ? [@" <- " stringByAppendingString:describe(under)] : @""];
}

static void say(NSString *step, NSDictionary *fields) {
  NSMutableDictionary *line = [NSMutableDictionary dictionaryWithDictionary:fields];
  line[@"step"] = step;
  line[@"ms"] = @((long)(-began.timeIntervalSinceNow * 1000));
  NSData *json = [NSJSONSerialization dataWithJSONObject:line options:NSJSONWritingSortedKeys error:nil];
  @synchronized(began) {
    fwrite(json.bytes, 1, json.length, stdout);
    fputc('\n', stdout);
    fflush(stdout);
  }
}

static NSData *unhex(const char *hex) {
  NSMutableData *out = [NSMutableData data];
  for (unsigned byte; sscanf(hex, "%2x", &byte) == 1; hex += 2) [out appendBytes:&(uint8_t){byte} length:1];
  return out;
}

// Keeps keys in memory, in place of Apple's keychain store.
@interface Keys : NSObject
@property id me;
@property NSMutableDictionary *accessories;
@end
@implementation Keys
- (BOOL)conformsToProtocol:(Protocol *)p { return YES; }
- (id)getLocalPairingIdentity:(NSError **)e { return self.me; }
- (id)getOrCreateLocalPairingIdentity:(NSError **)e { return self.me; }
- (id)readControllerPairingKeyForAccessory:(NSString *)name error:(NSError **)e { return self.me; }
- (NSString *)activeControllerPairingIdentifier { return [self.me valueForKey:@"identifier"]; }
- (BOOL)getControllerPublicKey:(id __autoreleasing *)pub secretKey:(id __autoreleasing *)secret username:(id __autoreleasing *)name allowCreation:(BOOL)c error:(NSError **)e {
  if (pub) *pub = [[self.me valueForKey:@"publicKey"] data];
  if (secret) *secret = [[self.me valueForKey:@"privateKey"] data];
  if (name) *name = self.activeControllerPairingIdentifier;
  return YES;
}
- (BOOL)getControllerPublicKey:(id __autoreleasing *)pub secretKey:(id __autoreleasing *)secret username:(id __autoreleasing *)name allowCreation:(BOOL)c forAccessory:(id)a error:(NSError **)e {
  return [self getControllerPublicKey:pub secretKey:secret username:name allowCreation:c error:e];
}
- (NSData *)readPublicKeyForAccessoryName:(NSString *)name registeredWithHomeKit:(BOOL *)registered error:(NSError **)e {
  NSData *key = self.accessories[name];
  if (registered) *registered = key != nil;
  return key;
}
- (BOOL)savePublicKey:(NSData *)key forAccessoryName:(NSString *)name error:(NSError **)e {
  self.accessories[name] = key;
  return YES;
}
- (BOOL)registerAccessoryWithHomeKit:(NSString *)name error:(NSError **)e { return YES; }
- (BOOL)establishRelationshipBetweenAccessoryAndControllerKey:(NSString *)name error:(NSError **)e { return YES; }
- (BOOL)isAccessoryAssociatedWithControllerKey:(NSString *)name controllerID:(id __autoreleasing *)who {
  if (who) *who = self.activeControllerPairingIdentifier;
  return self.accessories[name] != nil;
}
- (BOOL)deleteRemovedAccessoryKeyForName:(NSString *)name error:(NSError **)e { return YES; }
- (BOOL)removeAccessoryKeyForName:(NSString *)name error:(NSError **)e {
  [self.accessories removeObjectForKey:name];
  return YES;
}
- (NSArray *)allAccessoryPairingKeys { return @[ self.me ]; }
- (NSArray *)allHH2PairingKeys { return @[]; }
- (id)getAssociatedControllerKeyForAccessory:(NSString *)name { return self.me; }
- (id)readECDSAPairingKeyForAccessoryName:(NSString *)name registeredWithHomeKit:(BOOL *)registered error:(NSError **)e { return nil; }
- (BOOL)ecdsaPairingKeyExistsForAccessoryName:(NSString *)name { return NO; }
// Anything else it asks for is worth knowing about.
- (NSMethodSignature *)methodSignatureForSelector:(SEL)s {
  NSMethodSignature *known = [super methodSignatureForSelector:s];
  if (known) return known;
  struct objc_method_description d = protocol_getMethodDescription(objc_getProtocol("HAPKeyStore"), s, YES, YES);
  if (!d.types) d = protocol_getMethodDescription(objc_getProtocol("HAPKeyStore"), s, NO, YES);
  return d.types ? [NSMethodSignature signatureWithObjCTypes:d.types] : nil;
}
- (void)forwardInvocation:(NSInvocation *)call {
  say(@"key-store-asked", @{@"for" : NSStringFromSelector(call.selector)});
  uint8_t zero[16] = {0};
  if (call.methodSignature.methodReturnLength) [call setReturnValue:zero];
}
@end

@interface Client : NSObject
@property NSString *code;
@property BOOL guessedWrong;
@property (copy) Done pairing, discovering;
@property NSMutableArray *events;
@end
@implementation Client
- (BOOL)conformsToProtocol:(Protocol *)p { return YES; }
- (void)try:(NSString *)code on:(id)server {
  NSError *error;
  if (![server tryPairingPassword:code onboardingSetupPayloadString:nil error:&error]) say(@"setup-code", @{@"error" : describe(error) ?: @"refused"});
}
// Get it wrong once, like a person might: the bridge must refuse, and then take the right one.
- (void)accessoryServer:(id)s promptUserForPasswordWithType:(NSUInteger)type {
  say(@"asked-for-setup-code", @{@"answer" : self.guessedWrong ? @"right" : @"wrong"});
  [self try:self.guessedWrong ? self.code : [self.code isEqual:@"111-22-333"] ? @"123-45-678" : @"111-22-333" on:s];
  self.guessedWrong = YES;
}
- (void)accessoryServer:(id)s didReceiveBadPasswordThrottleAttemptsWithDelay:(NSInteger)wait {
  say(@"wrong-code-refused", @{@"wait" : @(wait)});
  [self try:self.code on:s];
}
- (void)accessoryServer:(id)s requestUserPermission:(NSInteger)what accessoryInfo:(id)info error:(NSError *)error {
  say(@"asked-permission", @{@"kind" : @(what), @"why" : describe(error) ?: NSNull.null});
  [s continuePairingAfterAuthPrompt];
}
- (void)accessoryServer:(id)s didStopPairingWithError:(NSError *)error {
  Done done = self.pairing;
  self.pairing = nil;
  if (done) done(error);
}
- (void)accessoryServer:(id)s didDiscoverAccessories:(NSArray *)found transaction:(id)t error:(NSError *)error {
  say(@"accessory-list", @{@"count" : @(found.count), @"error" : describe(error) ?: NSNull.null});
  Done done = self.discovering;
  self.discovering = nil;
  if (done) done(error);
}
- (void)accessoryServer:(id)s didUpdateValuesForCharacteristics:(NSArray *)changed stateNumber:(id)n broadcast:(BOOL)b {
  for (id c in changed) {
    NSString *value = [NSString stringWithFormat:@"%@", [c valueForKey:@"value"]];
    say(@"event", @{@"iid" : [c instanceID], @"value" : value});
    @synchronized(self.events) { [self.events addObject:value]; }
  }
}
- (void)accessoryServer:(id)s didUpdateConnectionState:(BOOL)up linkLayerType:(NSInteger)l withError:(NSError *)error {
  say(@"connection", @{@"up" : @(up), @"error" : describe(error) ?: NSNull.null});
}
- (void)accessoryServer:(id)s didDisconnectWithError:(NSError *)error {
  say(@"disconnected", @{@"error" : describe(error) ?: NSNull.null});
}
- (void)accessoryServer:(id)s updatePairingProgress:(NSInteger)p {}
- (void)accessoryServer:(id)s didUpdateHasPairings:(BOOL)has {}
- (void)accessoryServerDidUpdateStateNumber:(id)s {}
- (void)accessoryServer:(id)s didUpdateCategory:(id)c {}
- (void)accessoryServer:(id)s didUpdateName:(id)n {}
- (void)accessoryServer:(id)s didFinishAuth:(NSError *)error { say(@"certificate-check", @{@"error" : describe(error) ?: NSNull.null}); }
- (void)accessoryServer:(id)s validateUUID:(id)u token:(id)t model:(id)m { say(@"asked-to-validate", @{}); }
- (void)accessoryServer:(id)s validateCert:(id)c model:(id)m { say(@"asked-to-validate", @{}); }
- (void)accessoryServer:(id)s authenticateUUID:(id)u token:(id)t { say(@"asked-to-validate", @{}); }
- (void)accessoryServer:(id)s confirmUUID:(id)u token:(id)t { say(@"asked-to-validate", @{}); }
- (void)wire:(NSString *)way headers:(id)headers body:(id)body {
  if (!getenv("WIRE")) return;
  NSString *(^text)(id) = ^NSString *(id it) {
    if ([it isKindOfClass:NSData.class]) return [[NSString alloc] initWithData:it encoding:NSUTF8StringEncoding] ?: @"(binary)";
    return [it description] ?: @"";
  };
  NSString *head = text(headers);
  // Never print what pairing exchanges, even though these keys are thrown away.
  BOOL hide = [head containsString:@"/pair"] || [head containsString:@"tlv8"];
  say(way, @{@"headers" : head, @"body" : hide ? @"(pairing)" : text(body)});
}
- (void)accessoryServerIP:(id)s willSendHTTPHeaders:(id)h httpBody:(id)b { [self wire:@"sent" headers:h body:b]; }
- (void)accessoryServerIP:(id)s didReceiveHTTPHeaders:(id)h httpBody:(id)b { [self wire:@"received" headers:h body:b]; }
- (void)accessoryServerNeedsOwnershipToken:(id)s { say(@"asked-for-ownership-token", @{}); }
@end

// Runs one step that finishes on `queue`, and waits for it.
static BOOL step(NSString *name, NSDictionary *fields, double limit, void (^work)(void (^)(NSError *, NSDictionary *))) {
  dispatch_semaphore_t finished = dispatch_semaphore_create(0);
  NSDate *start = NSDate.date;
  __block BOOL ok = NO;
  work(^(NSError *error, NSDictionary *more) {
    NSMutableDictionary *line = [NSMutableDictionary dictionaryWithDictionary:fields];
    [line addEntriesFromDictionary:more ?: @{}];
    line[@"took"] = @((long)(-start.timeIntervalSinceNow * 1000));
    if (error) line[@"error"] = describe(error);
    ok = error == nil;
    say(name, line);
    dispatch_semaphore_signal(finished);
  });
  if (dispatch_semaphore_wait(finished, dispatch_time(DISPATCH_TIME_NOW, limit * NSEC_PER_SEC))) {
    say(name, @{@"error" : @"no answer"});
    return NO;
  }
  return ok;
}

static NSError *firstError(NSArray *answers, NSError *error) {
  if (error) return error;
  for (id a in answers)
    if ([a valueForKey:@"error"]) return [a valueForKey:@"error"];
  return nil;
}

int main(int argc, char **argv) {
  @autoreleasepool {
    if (argc != 6) return 2;
    began = NSDate.date;
    queue = dispatch_queue_create("check", DISPATCH_QUEUE_SERIAL);
    if (!dlopen("/System/Library/PrivateFrameworks/CoreHAP.framework/CoreHAP", RTLD_NOW)) {
      say(@"failed", @{@"error" : @(dlerror())});
      return 1;
    }
    NSDictionary *txt = [NSJSONSerialization JSONObjectWithData:[NSData dataWithBytes:argv[3] length:strlen(argv[3])] options:0 error:nil];
    NSMutableDictionary *record = [NSMutableDictionary dictionary];
    for (NSString *key in txt) record[key] = [[txt[key] description] dataUsingEncoding:NSUTF8StringEncoding];

    // CoreHAP asks its Bonjour record for a name to resolve. Answer with this machine's own address,
    // so that nothing is looked up.
    static char address[32];
    snprintf(address, sizeof address, "127.0.0.1:%d", atoi(argv[1]));
    Class Server = NSClassFromString(@"HAPAccessoryServerIP");
    class_replaceMethod(Server, NSSelectorFromString(@"getBonjourDeviceDNSName:"),
                        imp_implementationWithBlock(^int(id self, id __autoreleasing *name) {
                          *name = @(address);
                          return 0;
                        }), "i24@0:8^@16");

    Class Key = NSClassFromString(@"HMFPairingKey");
    Keys *keys = [Keys new];
    keys.accessories = [NSMutableDictionary dictionary];
    keys.me = [[NSClassFromString(@"HAPPairingIdentity") alloc] initWithIdentifier:NSUUID.UUID.UUIDString
                                                                        publicKey:[[Key alloc] initWithPairingKeyData:unhex(argv[4])]
                                                                       privateKey:[[Key alloc] initWithPairingKeyData:unhex(argv[5])]];
    Client *client = [Client new];
    client.code = @(argv[2]);
    client.events = [NSMutableArray array];
    NSDictionary *info = @{@"name" : @"Tide Cottage Bridge", @"type" : @"_hap._tcp", @"domain" : @"local.",
                           @"txt" : [NSNetService dataFromTXTRecordDictionary:record]};
    id server = [[Server alloc] initWithBonjourDeviceInfo:info keyStore:keys browser:nil discoveryMethod:0];
    if (!server) {
      say(@"failed", @{@"error" : @"Apple's code refused the TXT record"});
      return 1;
    }
    [server setDelegate:client queue:queue];

    BOOL paired = step(@"pair", @{}, 30, ^(void (^done)(NSError *, NSDictionary *)) {
      client.pairing = ^(NSError *e) { done(e, nil); };
      id request = [NSClassFromString(@"HAPAccessoryPairingRequest") new];
      [request setPairingIdentity:keys.me];
      [request setRequiresUserConsent:NO];
      [server startPairingWithRequest:request];
    });
    if (!paired) return 1;

    if (!step(@"list", @{}, 60, ^(void (^done)(NSError *, NSDictionary *)) {
          client.discovering = ^(NSError *e) { done(e, nil); };
          [server discoverAccessories];
        })) return 1;

    NSMutableDictionary *known = [NSMutableDictionary dictionary]; // "service/characteristic" -> the first one
    NSString *(^shorten)(NSString *) = ^(NSString *uuid) {
      return [uuid hasSuffix:@"-0000-1000-8000-0026BB765291"]
                 ? [NSString stringWithFormat:@"%X", (unsigned)strtoul([uuid substringToIndex:8].UTF8String, NULL, 16)] : uuid;
    };
    for (id accessory in [server accessories]) {
      NSMutableArray *services = [NSMutableArray array];
      for (id service in [accessory services]) {
        [services addObject:shorten([service valueForKey:@"type"])];
        for (id c in [service characteristics]) {
          NSString *path = [NSString stringWithFormat:@"%@/%@", shorten([service valueForKey:@"type"]), shorten([c valueForKey:@"type"])];
          if (!known[path]) known[path] = c;
        }
      }
      say(@"accessory", @{@"aid" : [accessory instanceID], @"services" : services});
    }

    BOOL (^get)(NSString *, NSString *) = ^(NSString *name, NSString *path) {
      return step(@"read", @{@"what" : name}, 30, ^(void (^done)(NSError *, NSDictionary *)) {
        if (!known[path]) return done([NSError errorWithDomain:@"not there" code:0 userInfo:nil], nil);
        [server readCharacteristicValues:@[ known[path] ] timeout:20 expiry:nil completionQueue:queue
                       completionHandler:^(NSArray *answers, NSError *error) {
                         done(firstError(answers, error), @{@"value" : [NSString stringWithFormat:@"%@", [answers.firstObject valueForKey:@"value"]]});
                       }];
      });
    };
    BOOL (^set)(NSString *, NSString *, id, BOOL) = ^(NSString *name, NSString *path, id value, BOOL timed) {
      return step(timed ? @"timed-write" : @"write", @{@"what" : name, @"value" : value}, 30, ^(void (^done)(NSError *, NSDictionary *)) {
        if (!known[path]) return done([NSError errorWithDomain:@"not there" code:0 userInfo:nil], nil);
        id request = [NSClassFromString(@"HAPCharacteristicWriteRequestTuple") writeRequestTupleForCharacteristic:known[path] value:value
                                                                                               authorizationData:nil timedWrite:timed responseValue:NO type:0];
        [server writeCharacteristicValues:@[ request ] timeout:20 expiry:nil completionQueue:queue
                        completionHandler:^(NSArray *answers, NSError *error) { done(firstError(answers, error), nil); }];
      });
    };
    // Subscribes to the door contact and the bolt. A subscription ends with its connection.
    BOOL (^subscribe)(NSString *) = ^(NSString *name) {
      return step(name, @{@"what" : @"door contact, lock state"}, 30, ^(void (^done)(NSError *, NSDictionary *)) {
        if (!known[@"80/6A"] || !known[@"45/1D"]) return done([NSError errorWithDomain:@"not there" code:0 userInfo:nil], nil);
        [server enableEvents:YES forCharacteristics:@[ known[@"80/6A"], known[@"45/1D"] ]
            withCompletionHandler:^(NSArray *answers, NSError *error) { done(firstError(answers, error), nil); } queue:queue];
      });
    };
    NSUInteger (^events)(void) = ^{ @synchronized(client.events) { return client.events.count; } };
    BOOL (^eventSince)(NSUInteger, NSString *) = ^(NSUInteger before, NSString *name) {
      NSDate *limit = [NSDate dateWithTimeIntervalSinceNow:15];
      while (events() == before && limit.timeIntervalSinceNow > 0) usleep(50000);
      say(name, @{@"got" : events() > before ? @YES : @NO});
      return (BOOL)(events() > before);
    };
    // What a lock refuses is its own business, so these two only report. Either the bolt or the door
    // contact must send an event.
    BOOL (^moveBolt)(NSString *) = ^(NSString *name) {
      NSUInteger before = events();
      set(@"unlock", @"45/1E", @0, NO);
      set(@"unlock", @"45/1E", @0, YES);
      return eventSince(before, name);
    };

    BOOL ok = YES;
    ok &= get(@"light on", @"43/25");
    ok &= get(@"door contact", @"80/6A");
    if (known[@"80/75"]) ok &= get(@"door sensor works", @"80/75");
    if (known[@"80/77"]) ok &= get(@"door sensor fault", @"80/77");
    if (known[@"83/70"]) ok &= get(@"leak", @"83/70");
    if (known[@"83/75"]) ok &= get(@"leak sensor works", @"83/75");
    if (known[@"83/77"]) ok &= get(@"leak sensor fault", @"83/77");
    ok &= get(@"lock target", @"45/1E");
    ok &= set(@"light on", @"43/25", @YES, NO);
    if (known[@"43/8"]) ok &= set(@"light brightness", @"43/8", @42, NO);
    if (known[@"B7/29"]) ok &= set(@"fan speed", @"B7/29", @60, NO);
    ok &= get(@"light on", @"43/25");
    ok &= subscribe(@"subscribe");
    ok &= moveBolt(@"event-arrived");
    ok &= get(@"lock target", @"45/1E");
    ok &= set(@"lock", @"45/1E", @1, YES);

    say(@"restart-the-bridge", @{}); // check.mjs restarts it, then writes a line to standard input
    char line[8];
    if (!fgets(line, sizeof line, stdin)) return 1;
    BOOL back = NO;
    for (int tries = 1; tries <= 20 && !back; tries++) {
      back = get(@"light on, after the restart", @"43/25");
      if (!back) sleep(1);
    }
    ok &= back;
    ok &= subscribe(@"subscribe-again");
    ok &= moveBolt(@"event-arrived-after-restart");

    ok &= step(@"list-pairings", @{}, 30, ^(void (^done)(NSError *, NSDictionary *)) {
      [server listPairingsWithCompletionQueue:queue completionHandler:^(NSArray *found, NSError *error) {
        done(error, @{@"count" : @(found.count)});
      }];
    });
    ok &= step(@"unpair", @{}, 30, ^(void (^done)(NSError *, NSDictionary *)) {
      [server removePairingForCurrentControllerOnQueue:queue completion:^(NSError *error) { done(error, nil); }];
    });
    say(@"done", @{@"ok" : ok ? @YES : @NO});
    return ok ? 0 : 1;
  }
}
